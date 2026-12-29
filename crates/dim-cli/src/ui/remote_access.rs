use super::{
    i18n::{t, tf},
    list_panel::{Event, Item, ListPanel},
    prompts::Effect,
    render::panel::{bordered, confirm_panel, wrap},
    terminal::{KeyCode, KeyEvent},
    theme::Palette,
};
use crate::{
    commands::devices::{display_host, link_label},
    commands::sharing::{self, PairedPeer, RevokePeerResult, Status},
};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError, channel},
    time::{Duration, Instant},
};

const ACCOUNT: &str = "Dim account remote access";
#[derive(Default, Deserialize)]
struct Account {
    #[serde(default)]
    changed: bool,
    available: bool,
    owner: Option<String>,
    account: Option<String>,
    enabled: bool,
    authorized: bool,
    #[serde(default)]
    devices: Vec<Device>,
    invitation: Option<Invitation>,
}

#[derive(Clone, Deserialize)]
struct Device {
    id: String,
    label: String,
    generation: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Invitation {
    pair_code: String,
    expires_at: jiff::Timestamp,
    qr_payload: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingCode {
    code: String,
    expires_at: jiff::Timestamp,
}

enum Page {
    Home,
    AfterLogin,
    Lan,
    Tailnet,
    Account,
    Consent,
    Add,
    Methods(Box<Page>),
    Devices,
    Device(Device),
    Revoke(Device),
    PairedPeers,
    PairedPeer(PairedPeer),
    RevokePeer(PairedPeer),
    Name(String),
    Edit(&'static str, String),
    Reset,
    Addresses(&'static str),
    NativeCode(&'static str, PairingCode),
    Invite(Invitation, bool),
    Expired(&'static str),
}
#[derive(Clone, Copy, PartialEq)]
enum HostAction {
    Status,
    Authorize,
    Enable,
    Disable,
    Devices,
    Invite,
    Revoke,
}
impl HostAction {
    fn arg(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Authorize => "authorize",
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Devices => "devices",
            Self::Invite => "invite",
            Self::Revoke => "revoke",
        }
    }
    fn writing(self) -> bool {
        !matches!(self, Self::Status | Self::Devices)
    }
}
enum Reply {
    Native(Status),
    Code(&'static str, PairingCode),
    Host(HostAction, Account),
    PairedPeers(Vec<PairedPeer>),
    RevokedPeer(RevokePeerResult),
}
type Pending = Receiver<Result<Reply, String>>;

fn host_command(home: &Path, args: &[String]) -> crate::Result<Account> {
    let out = sharing::command(home)?
        .arg("account-host")
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr)
            .trim()
            .to_owned()
            .into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}
fn worker(run: impl FnOnce() -> crate::Result<Reply> + Send + 'static) -> Pending {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(run().map_err(|e| crate::sanitize::safe_line(&e.to_string())));
    });
    rx
}

fn info_row(text: impl Into<String>) -> Item {
    let mut item = Item::heading(text);
    item.sticky = true;
    item
}

pub struct RemoteAccess {
    home: PathBuf,
    page: Page,
    list: ListPanel,
    native: Option<Status>,
    account: Option<Account>,
    devices: Vec<Device>,
    paired_peers: Vec<PairedPeer>,
    return_invitation: Option<Invitation>,
    devices_loaded: bool,
    paired_peers_loaded: bool,
    native_pending: Option<(Pending, bool)>,
    peers_pending: Option<(Pending, bool)>,
    account_pending: Option<(Pending, HostAction)>,
    error: Option<String>,
    refresh: Instant,
}

impl RemoteAccess {
    pub fn new(home: PathBuf) -> Self {
        Self::open(home, Page::Home)
    }
    pub fn account_details(home: PathBuf) -> Self {
        Self::open(home, Page::Account)
    }
    pub fn after_login(home: PathBuf) -> Self {
        Self::open(home, Page::AfterLogin)
    }
    fn open(home: PathBuf, page: Page) -> Self {
        let mut panel = Self::empty(home, page);
        panel.native_request(vec!["status".into()], None);
        panel.peers_request(vec!["peers".into()]);
        panel.host(HostAction::Status, None);
        panel
    }
    fn empty(home: PathBuf, page: Page) -> Self {
        Self {
            home,
            page,
            list: Self::list("Remote access"),
            native: None,
            account: None,
            devices: vec![],
            paired_peers: vec![],
            return_invitation: None,
            devices_loaded: false,
            paired_peers_loaded: false,
            native_pending: None,
            peers_pending: None,
            account_pending: None,
            error: None,
            refresh: Instant::now(),
        }
    }
    fn list(title: &'static str) -> ListPanel {
        ListPanel::new(
            title,
            t("↑↓ move · Enter select · Esc back"),
            "Loading…",
            "",
            "",
            false,
        )
        .without_filter()
    }
    fn route(&mut self, page: Page, focus: Option<&str>) {
        if self
            .account_pending
            .as_ref()
            .is_some_and(|(_, a)| matches!(a, HostAction::Devices))
        {
            self.account_pending = None;
        }
        self.page = page;
        self.error = None;
        self.rebuild(focus);
    }
    fn native_request(&mut self, args: Vec<String>, method: Option<&'static str>) {
        let home = self.home.clone();
        let writing = args[0] != "status";
        let rx = worker(move || {
            if let Some(id) = method {
                Ok(Reply::Code(id, sharing::setting(&home, &args)?))
            } else {
                Ok(Reply::Native(sharing::setting(&home, &args)?))
            }
        });
        self.native_pending = Some((rx, writing));
        self.redraw();
    }
    fn peers_request(&mut self, args: Vec<String>) {
        let home = self.home.clone();
        let writing = args.first().is_some_and(|op| op == "revoke");
        let rx = worker(move || {
            if writing {
                Ok(Reply::RevokedPeer(sharing::setting(&home, &args)?))
            } else {
                Ok(Reply::PairedPeers(sharing::setting(&home, &args)?))
            }
        });
        self.peers_pending = Some((rx, writing));
        self.redraw();
    }
    fn host(&mut self, action: HostAction, device: Option<&Device>) {
        let mut args = vec![action.arg().into()];
        if action != HostAction::Status {
            let Some(owner) = self.account.as_ref().and_then(|s| s.owner.clone()) else {
                return;
            };
            args.push(owner);
        }
        if let Some(d) = device {
            args.extend([d.id.clone(), d.generation.clone()])
        }
        let home = self.home.clone();
        self.account_pending = Some((
            worker(move || Ok(Reply::Host(action, host_command(&home, &args)?))),
            action,
        ));
        self.redraw();
    }
    fn writing(&self) -> bool {
        self.native_pending.as_ref().is_some_and(|(_, w)| *w)
            || self.peers_pending.as_ref().is_some_and(|(_, w)| *w)
            || self
                .account_pending
                .as_ref()
                .is_some_and(|(_, a)| a.writing())
    }
    fn peer_display_name(peer: &PairedPeer) -> String {
        if peer.legacy {
            t("Pre-upgrade pairings (shared credential)").to_owned()
        } else {
            crate::sanitize::safe_line(&peer.name)
        }
    }
    fn peer_transport_label(transport: &str) -> &str {
        match transport {
            "lan" | "tailscale" => link_label(transport),
            "legacy" => t("LAN / Tailscale"),
            other => other,
        }
    }
    fn redraw(&mut self) {
        let selected = self.list.selected_id();
        self.rebuild(selected.as_deref());
    }
    fn on(&self, id: &str) -> bool {
        match id {
            "rcp" => self.account.as_ref().is_some_and(|s| s.enabled),
            "lan" => self.native.as_ref().is_some_and(|s| s.lan_enabled),
            "tailscale" => self.native.as_ref().is_some_and(|s| s.tailnet_enabled),
            _ => false,
        }
    }
    fn methods(&self) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        [("rcp", ACCOUNT), ("lan", "LAN"), ("tailscale", "Tailscale")]
            .into_iter()
            .filter(|(id, _)| self.on(id))
    }
    fn rebuild(&mut self, focus: Option<&str>) {
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let row = |id: &str, label: &str, v: &str| Item::new(id, t(label), v);
        let toggle = |id: &str, label: &str| {
            let loaded = if id == "rcp" {
                self.account.is_some()
            } else {
                self.native.is_some()
            };
            row(
                id,
                label,
                if !loaded {
                    "…"
                } else if self.on(id) {
                    t("on")
                } else {
                    t("off")
                },
            )
        };
        let title = match &self.page {
            Page::Home => {
                items.extend([
                    toggle("lan", "LAN"),
                    toggle("tailscale", "Tailscale"),
                    toggle("rcp", ACCOUNT),
                    row(
                        "paired",
                        "Paired computers",
                        &if self.paired_peers_loaded {
                            self.paired_peers.len().to_string()
                        } else {
                            "›".into()
                        },
                    ),
                    row("add", "Add device", "›"),
                    row(
                        "devices",
                        "Authorized devices",
                        &if self.devices_loaded {
                            self.devices.len().to_string()
                        } else {
                            "›".into()
                        },
                    ),
                ]);
                "Remote access"
            }
            Page::Lan => {
                items.push(toggle("lan", "Allow connections"));
                if let Some(s) = &self.native {
                    items.push(row(
                        "name",
                        "Computer name",
                        &crate::sanitize::safe_line(&s.name),
                    ));
                    if s.lan_enabled {
                        items.push(row("addresses", "Addresses", "›"));
                    }
                    if let Some(err) = s
                        .types
                        .iter()
                        .find(|l| l.id == "lan")
                        .and_then(|l| l.error.as_deref())
                    {
                        notes.push(crate::sanitize::safe_line(err));
                    }
                }
                items.push(row("reset", "Revoke all local pairings", "›"));
                "LAN"
            }
            Page::Tailnet => {
                items.push(toggle("tailscale", "Allow connections"));
                if let Some(s) = &self.native {
                    items.push(row(
                        "backend",
                        "Backend",
                        s.tailnet_config.node.as_deref().unwrap_or("system"),
                    ));
                    items.push(row(
                        "allow",
                        "Allowed node or tag",
                        s.tailnet_config.allow.as_deref().unwrap_or("—"),
                    ));
                    if let Some(link) = s.types.iter().find(|l| l.id == "tailscale") {
                        if !link.routes.is_empty() {
                            items.push(row("addresses", "Addresses", "›"));
                        }
                        if let Some(message) = &link.error {
                            notes.push(
                                t(match message.as_str() {
                                    "tailscaled-unavailable" => "Tailscale is not running",
                                    "tailnet-not-ready" => "Sign in to Tailscale",
                                    "node-key-expired" => "Tailscale node key expired",
                                    "choose an allowed tailnet node or tag" => {
                                        "Choose an allowed node or tag"
                                    }
                                    s => s,
                                })
                                .to_owned(),
                            );
                        }
                    }
                }
                "Tailscale"
            }
            Page::Account | Page::AfterLogin => {
                if let Some(a) = &self.account {
                    if let Some(label) = &a.account {
                        items.push(info_row(crate::sanitize::safe_line(label)));
                    }
                    if !a.available {
                        notes.push(t("Account sharing is unavailable in this build.").into());
                    } else if a.owner.is_none() {
                        items.push(row("rcp", "Sign in", "›"));
                    }
                }
                ACCOUNT
            }
            Page::Consent => {
                if let Some(label) = self.account.as_ref().and_then(|a| a.account.as_ref()) {
                    items.push(info_row(crate::sanitize::safe_line(label)));
                }
                items.extend([
                    row("confirm", "Authorize and enable", ""),
                    row("cancel", "Cancel", ""),
                ]);
                ACCOUNT
            }
            Page::Add => {
                if self.methods().next().is_none()
                    && self.native.is_some()
                    && self.account.is_some()
                {
                    notes.push(t("Enable a connection method first.").into());
                    items.push(row("choose", "Connection method", "›"));
                }
                "Add device"
            }
            Page::Methods(_) => {
                items.extend(self.methods().map(|(id, label)| row(id, label, "")));
                "Connection method"
            }
            Page::NativeCode(id, code) => {
                items.push(info_row(&code.code));
                if let Some(link) = self
                    .native
                    .iter()
                    .flat_map(|s| &s.types)
                    .find(|l| l.id == *id)
                {
                    items.extend(
                        link.routes
                            .iter()
                            .filter_map(|r| display_host(&r.address))
                            .map(info_row),
                    );
                }
                notes.push(t("Valid for five minutes and one computer.").into());
                if self.methods().count() > 1 {
                    items.push(row("switch", "Connection method", link_label(id)));
                }
                "Pairing code"
            }
            Page::Devices => {
                items.extend(
                    self.devices
                        .iter()
                        .map(|d| Item::new(&d.id, crate::sanitize::safe_line(&d.label), "›")),
                );
                if self.account_pending.is_none() && self.error.is_none() {
                    notes.push(t("Lists Dim-account authorizations only; LAN and Tailscale pairings stay under their own method.").into());
                    if self.devices.is_empty() {
                        notes.push(
                            if self.account.as_ref().is_some_and(|a| !a.available) {
                                t("Account sharing is unavailable in this build.")
                            } else {
                                t("No authorized devices")
                            }
                            .into(),
                        );
                    }
                }
                "Authorized devices"
            }
            Page::Device(d) => {
                items.extend([
                    info_row(crate::sanitize::safe_line(&d.label)),
                    info_row(t(ACCOUNT)),
                ]);
                items.push(row("revoke", "Revoke access", "›"));
                "Device authorization"
            }
            Page::Revoke(d) => {
                items.push(info_row(crate::sanitize::safe_line(&d.label)));
                items.extend([
                    row("cancel", "Cancel", ""),
                    row("confirm", "Revoke access", ""),
                ]);
                "Revoke access?"
            }
            Page::PairedPeers => {
                items.extend(self.paired_peers.iter().map(|peer| {
                    let status = if peer.revoking {
                        t("Removing")
                    } else if peer.connected {
                        t("Online")
                    } else {
                        t("Offline")
                    };
                    Item::new(
                        &peer.id,
                        Self::peer_display_name(peer),
                        format!(
                            "{} · {}  ›",
                            Self::peer_transport_label(&peer.transport),
                            status
                        ),
                    )
                }));
                if self.peers_pending.is_none() && self.error.is_none() {
                    notes.push(t("Lists computers paired via LAN or Tailscale.").into());
                    if self.paired_peers.is_empty() {
                        notes.push(t("No paired computers").into());
                    }
                }
                "Paired computers"
            }
            Page::PairedPeer(peer) => {
                let current = self
                    .paired_peers
                    .iter()
                    .find(|item| item.id == peer.id)
                    .unwrap_or(peer);
                let status = if current.revoking {
                    t("Removing")
                } else if current.connected {
                    t("Online")
                } else {
                    t("Offline")
                };
                items.extend([
                    info_row(Self::peer_display_name(current)),
                    info_row(tf(
                        "Method: {method}",
                        &[("method", Self::peer_transport_label(&current.transport))],
                    )),
                    info_row(tf("Status: {status}", &[("status", status)])),
                ]);
                if let Some(paired_at) = current.paired_at.as_deref() {
                    let formatted = sharing::format_timestamp(paired_at);
                    items.push(info_row(tf("Paired: {time}", &[("time", &formatted)])));
                }
                let last_connected = current
                    .last_connected_at
                    .as_deref()
                    .map(sharing::format_timestamp)
                    .unwrap_or_else(|| t("Never").to_owned());
                items.push(info_row(tf(
                    "Last connected: {time}",
                    &[("time", &last_connected)],
                )));
                items.push(row("revoke", "Remove computer", "›"));
                "Paired computer"
            }
            Page::RevokePeer(peer) => {
                items.push(info_row(Self::peer_display_name(peer)));
                items.extend([
                    row("cancel", "Cancel", ""),
                    row("confirm", "Remove computer", ""),
                ]);
                notes.push(
                    t("Disconnects this computer and requires pairing again. Other paired computers stay connected.")
                        .into(),
                );
                "Remove computer?"
            }
            Page::Invite(invite, false) => {
                items.push(info_row(crate::sanitize::safe_line(&invite.pair_code)));
                if self.methods().count() > 1 {
                    items.push(row("switch", "Connection method", t(ACCOUNT)));
                }
                if !invite.qr_payload.is_empty() {
                    items.push(row("qr", "Show QR code", "›"));
                }
                items.push(row("devices", "Authorized devices", "›"));
                "Account invitation"
            }
            Page::Expired(_) => {
                notes.push(t("Pairing code expired.").into());
                items.push(row("again", "Generate a new code", ""));
                "Add device"
            }
            _ => return,
        };
        if let Some(err) = &self.error {
            notes.push(t(err).to_owned());
            if matches!(
                self.page,
                Page::Home | Page::Devices | Page::PairedPeers | Page::Account | Page::Add
            ) {
                items.push(row("retry", "Reload", ""));
            }
        }
        if self.writing()
            || matches!(self.page, Page::Devices) && self.account_pending.is_some()
            || matches!(self.page, Page::PairedPeers) && self.peers_pending.is_some()
        {
            notes.push(t("Loading…").into());
        }
        self.list = Self::list(title).with_notes(notes);
        self.list.set_items(Ok(items), focus);
        self.home_hint();
    }
    fn home_hint(&mut self) {
        if matches!(self.page, Page::Home) {
            let method = self
                .list
                .selected_id()
                .is_some_and(|id| matches!(id.as_str(), "lan" | "tailscale" | "rcp"));
            self.list.set_hint(
                if method {
                    t("Space toggle · Enter open · Esc back")
                } else {
                    t("↑↓ move · Enter select · Esc back")
                }
                .into(),
            );
        }
    }
    fn preferred_invite(&mut self) {
        let first = self.methods().next();
        if let Some((id, _)) = first {
            self.add(id);
        }
    }
    fn toggle(&mut self, id: &str) -> Effect {
        if id == "rcp" {
            let Some(a) = &self.account else {
                return Effect::None;
            };
            if !a.available {
                self.route(Page::Account, None);
            } else if a.enabled {
                self.host(HostAction::Disable, None);
            } else if a.owner.is_none() {
                if sharing::proxy().is_some() {
                    self.route(Page::Account, None);
                    self.error = Some(sharing::unavailable("Sign in"));
                    self.redraw();
                    return Effect::None;
                }
                return Effect::RemoteAccessLogin;
            } else if a.authorized {
                self.host(HostAction::Enable, None);
            } else {
                self.route(Page::Consent, None);
            }
        } else if self.native.is_some() {
            self.native_request(
                vec![
                    "method".into(),
                    id.into(),
                    if self.on(id) { "off" } else { "on" }.into(),
                ],
                None,
            )
        }
        Effect::None
    }
    fn add(&mut self, method: &'static str) {
        match method {
            "rcp" => self.host(HostAction::Invite, None),
            id => self.native_request(vec!["pair-code".into()], Some(id)),
        }
    }
    fn back(&mut self) -> Effect {
        match &self.page {
            Page::Home => return Effect::Close,
            Page::Lan => self.route(Page::Home, Some("lan")),
            Page::Tailnet => self.route(Page::Home, Some("tailscale")),
            Page::Account | Page::AfterLogin | Page::Consent => self.route(Page::Home, Some("rcp")),
            Page::Devices => {
                if let Some(invite) = self.return_invitation.take()
                    && self.on("rcp")
                {
                    self.route(Page::Invite(invite, false), Some("devices"));
                } else {
                    self.route(Page::Home, Some("devices"));
                }
            }
            Page::Add => self.route(Page::Home, Some("add")),
            Page::Device(d) => {
                let id = d.id.clone();
                self.route(Page::Devices, Some(&id));
            }
            Page::Revoke(d) => self.route(Page::Device(d.clone()), Some("revoke")),
            Page::PairedPeers => self.route(Page::Home, Some("paired")),
            Page::PairedPeer(p) => {
                let id = p.id.clone();
                self.route(Page::PairedPeers, Some(&id));
            }
            Page::RevokePeer(p) => self.route(Page::PairedPeer(p.clone()), Some("revoke")),
            Page::Reset => self.route(Page::Lan, Some("reset")),
            Page::Name(_) => self.route(Page::Lan, Some("name")),
            Page::Edit(setting, _) => self.route(Page::Tailnet, Some(setting)),
            Page::Addresses(id) => self.route(
                if *id == "lan" {
                    Page::Lan
                } else {
                    Page::Tailnet
                },
                Some("addresses"),
            ),
            Page::Invite(_, true) => {
                if let Page::Invite(_, show) = &mut self.page {
                    *show = false;
                }
                self.redraw();
            }
            Page::Methods(_) => {
                if let Page::Methods(previous) = std::mem::replace(&mut self.page, Page::Add) {
                    self.route(*previous, Some("switch"));
                }
            }
            Page::Invite(_, false) => self.route(Page::Home, Some("add")),
            Page::Expired(_) | Page::NativeCode(..) => self.route(Page::Home, Some("add")),
        }
        Effect::None
    }
    fn devices(&mut self) {
        self.route(Page::Devices, None);
        if self.account.as_ref().is_some_and(|a| a.authorized) {
            self.host(HostAction::Devices, None);
        }
    }
    fn pick(&mut self, id: &str) -> Effect {
        match (&self.page, id) {
            (Page::Home, "lan") => self.route(Page::Lan, None),
            (Page::Home, "tailscale") => self.route(Page::Tailnet, None),
            (Page::Home, "rcp") => self.route(Page::Account, None),
            (Page::Home, "add") => {
                self.route(Page::Add, None);
                self.preferred_invite();
            }
            (Page::Add, "choose") => self.route(Page::Home, Some("lan")),
            (Page::Add, "retry") => {
                self.error = None;
                if self.native.is_none() {
                    self.native_request(vec!["status".into()], None);
                }
                if self.account.is_none() {
                    self.host(HostAction::Status, None);
                }
                self.preferred_invite();
            }
            (Page::Invite(_, false), "devices") => {
                if let Page::Invite(invite, _) = std::mem::replace(&mut self.page, Page::Devices) {
                    self.return_invitation = Some(invite);
                }
                self.devices();
            }
            (Page::Invite(..) | Page::NativeCode(..), "switch") => {
                let prev = std::mem::replace(&mut self.page, Page::Add);
                let id = if let Page::NativeCode(id, _) = &prev {
                    *id
                } else {
                    "rcp"
                };
                self.route(Page::Methods(Box::new(prev)), Some(id));
            }
            (Page::Home, "devices") | (Page::Devices, "retry") => self.devices(),
            (Page::Home, "paired") | (Page::PairedPeers, "retry") => {
                self.route(Page::PairedPeers, None);
                self.peers_request(vec!["peers".into()]);
            }
            (Page::Account | Page::Home, "retry") => {
                self.native_request(vec!["status".into()], None);
                self.peers_request(vec!["peers".into()]);
                self.host(HostAction::Status, None);
            }
            (Page::Account, "rcp") | (Page::Lan, "lan") | (Page::Tailnet, "tailscale") => {
                return self.toggle(id);
            }
            (Page::Lan, "name") => {
                if let Some(s) = &self.native {
                    self.route(Page::Name(s.name.clone()), None);
                }
            }
            (Page::Lan, "addresses") => self.route(Page::Addresses("lan"), None),
            (Page::Tailnet, "addresses") => self.route(Page::Addresses("tailscale"), None),
            (Page::Lan, "reset") => self.route(Page::Reset, None),
            (Page::Tailnet, "backend" | "allow") => {
                if let Some(s) = &self.native {
                    let (key, value) = if id == "backend" {
                        (
                            "backend",
                            s.tailnet_config.node.as_deref().unwrap_or("system"),
                        )
                    } else {
                        ("allow", s.tailnet_config.allow.as_deref().unwrap_or(""))
                    };
                    self.route(Page::Edit(key, value.into()), None);
                }
            }
            (Page::Consent, "confirm") => self.host(HostAction::Authorize, None),
            (Page::Consent | Page::Revoke(_) | Page::RevokePeer(_), "cancel") => {
                return self.back();
            }
            (Page::Methods(_), "rcp") => self.add("rcp"),
            (Page::Methods(_), "lan") => self.add("lan"),
            (Page::Methods(_), "tailscale") => self.add("tailscale"),
            (Page::Expired(method), "again") => self.add(method),
            (Page::Invite(_, false), "qr") => {
                if let Page::Invite(_, show) = &mut self.page {
                    *show = true;
                }
            }
            (Page::Devices, _) => {
                if let Some(d) = self.devices.iter().find(|d| d.id == id) {
                    self.route(Page::Device(d.clone()), None);
                }
            }
            (Page::Device(d), "revoke") => self.route(Page::Revoke(d.clone()), Some("cancel")),
            (Page::Revoke(d), "confirm") => {
                let d = d.clone();
                self.host(HostAction::Revoke, Some(&d));
            }
            (Page::PairedPeers, _) => {
                if let Some(peer) = self.paired_peers.iter().find(|p| p.id == id) {
                    self.route(Page::PairedPeer(peer.clone()), None);
                }
            }
            (Page::PairedPeer(peer), "revoke") => {
                self.route(Page::RevokePeer(peer.clone()), Some("cancel"))
            }
            (Page::RevokePeer(peer), "confirm") => {
                let id = peer.id.clone();
                self.peers_request(vec!["revoke".into(), id]);
            }
            _ => {}
        }
        Effect::None
    }
    pub fn paste(&mut self, text: &str) {
        if let Page::Name(s) | Page::Edit(_, s) = &mut self.page {
            s.extend(text.chars().filter(|c| !c.is_control()));
        }
    }
    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        if self.writing() {
            return Effect::None;
        }
        if key.code == KeyCode::Esc {
            return self.back();
        }
        match &mut self.page {
            Page::Name(value) | Page::Edit(_, value) => match key.code {
                KeyCode::Enter => {
                    let v = value.trim().to_owned();
                    let args = if let Page::Edit(key, _) = self.page {
                        vec!["tailscale".into(), key.into(), v]
                    } else {
                        vec!["rename".into(), v]
                    };
                    self.native_request(args, None);
                }
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char(c) if !c.is_control() => value.push(c),
                _ => {}
            },
            Page::Reset => match key.code {
                KeyCode::Char('y') => self.native_request(vec!["reset".into()], None),
                KeyCode::Enter | KeyCode::Char('n') => return self.back(),
                _ => {}
            },
            Page::Addresses(_) | Page::Invite(_, true) => {
                if key.code == KeyCode::Enter {
                    return self.back();
                }
            }
            Page::Home if key.code == KeyCode::Char(' ') => {
                if let Some(id) = self
                    .list
                    .selected_id()
                    .filter(|id| matches!(id.as_str(), "rcp" | "lan" | "tailscale"))
                {
                    return self.toggle(&id);
                }
            }
            _ => {
                if let Event::Pick { id, .. } = self.list.handle_key(key) {
                    return self.pick(&id);
                }
                self.home_hint();
            }
        }
        Effect::None
    }
    pub fn tick(&mut self) -> bool {
        let now = jiff::Timestamp::now();
        let expired = match &self.page {
            Page::Invite(i, _) if now >= i.expires_at => Some("rcp"),
            Page::NativeCode(m, c) if now >= c.expires_at => Some(*m),
            _ => None,
        };
        if let Some(m) = expired {
            self.route(Page::Expired(m), None);
            return true;
        }
        let mut changed = false;
        let waiting_for_method = matches!(self.page, Page::Add) && self.methods().next().is_none();
        for slot in [0u8, 1, 2] {
            let polled = match slot {
                0 => self.native_pending.as_ref().map(|(r, _)| r.try_recv()),
                1 => self.account_pending.as_ref().map(|(r, _)| r.try_recv()),
                _ => self.peers_pending.as_ref().map(|(r, _)| r.try_recv()),
            };
            let result = match polled {
                None | Some(Err(TryRecvError::Empty)) => continue,
                Some(Err(TryRecvError::Disconnected)) => Err(t("Sharing helper stopped.").into()),
                Some(Ok(value)) => value,
            };
            let write = match slot {
                0 => self.native_pending.take().is_some_and(|(_, w)| w),
                1 => self
                    .account_pending
                    .take()
                    .is_some_and(|(_, a)| a.writing()),
                _ => self.peers_pending.take().is_some_and(|(_, w)| w),
            };
            match result {
                Ok(Reply::Native(s)) => {
                    self.native = Some(s);
                    if write {
                        self.error = None;
                        let was_reset = matches!(self.page, Page::Reset);
                        match self.page {
                            Page::Name(_) | Page::Reset | Page::Edit(..) => {
                                self.back();
                            }
                            _ => {}
                        }
                        if was_reset {
                            self.peers_request(vec!["peers".into()]);
                        }
                    }
                }
                Ok(Reply::PairedPeers(peers)) => {
                    self.paired_peers = peers;
                    self.paired_peers_loaded = true;
                    if self.error.is_none()
                        && let Page::PairedPeer(p) | Page::RevokePeer(p) = &self.page
                        && !self.paired_peers.iter().any(|item| item.id == p.id)
                    {
                        self.route(Page::PairedPeers, None);
                    }
                }
                Ok(Reply::RevokedPeer(revoked)) => {
                    self.paired_peers = revoked.peers;
                    self.paired_peers_loaded = true;
                    self.error = None;
                    self.route(Page::PairedPeers, None);
                }
                Ok(Reply::Code(id, c)) => self.route(Page::NativeCode(id, c), None),
                Ok(Reply::Host(action, mut a)) => {
                    let owner_changed = self
                        .account
                        .as_ref()
                        .is_some_and(|previous| previous.owner != a.owner);
                    if owner_changed || !a.enabled {
                        self.return_invitation = None;
                    }
                    if owner_changed {
                        self.devices.clear();
                        self.devices_loaded = false;
                    }
                    let changed = a.changed
                        || owner_changed
                            && matches!(
                                self.page,
                                Page::Consent
                                    | Page::Devices
                                    | Page::Device(_)
                                    | Page::Revoke(_)
                                    | Page::Invite(..)
                            );
                    let enabled = a.enabled;
                    let invite = a.invitation.take();
                    let devices = std::mem::take(&mut a.devices);
                    self.account = Some(a);
                    if changed || matches!(self.page, Page::Invite(..)) && !enabled {
                        self.devices.clear();
                        self.devices_loaded = false;
                        self.route(Page::Home, Some("rcp"));
                        self.error = Some(t("Account sharing changed.").into());
                        self.redraw();
                        return true;
                    }
                    if action == HostAction::Status && matches!(self.page, Page::AfterLogin) {
                        self.route(Page::Account, None);
                        if self
                            .account
                            .as_ref()
                            .is_some_and(|a| a.available && a.owner.is_some() && !a.enabled)
                        {
                            self.toggle("rcp");
                        }
                    }
                    if matches!(
                        action,
                        HostAction::Devices | HostAction::Invite | HostAction::Revoke
                    ) {
                        self.devices = devices;
                        self.devices_loaded = true;
                    }
                    match action {
                        HostAction::Invite => {
                            if let Some(i) = invite {
                                self.route(Page::Invite(i, false), Some("qr"));
                            }
                        }
                        HostAction::Enable | HostAction::Authorize | HostAction::Disable => {
                            self.route(Page::Home, Some("rcp"))
                        }
                        HostAction::Revoke => self.route(Page::Devices, None),
                        HostAction::Status
                            if (matches!(self.page, Page::Devices)
                                || matches!(self.page, Page::Home) && !self.devices_loaded)
                                && self.account.as_ref().is_some_and(|s| s.authorized) =>
                        {
                            self.host(HostAction::Devices, None)
                        }
                        _ => {}
                    }
                }
                Err(e) => {
                    if slot == 1
                        && let Page::Revoke(d) = &self.page
                    {
                        self.route(Page::Device(d.clone()), Some("revoke"));
                    } else if slot == 2
                        && let Page::RevokePeer(p) = &self.page
                    {
                        self.route(Page::PairedPeer(p.clone()), Some("revoke"));
                    }
                    self.error = Some(e);
                }
            }
            self.refresh = Instant::now() + Duration::from_secs(3);
            changed = true;
        }
        if changed {
            if waiting_for_method && matches!(self.page, Page::Add) && !self.writing() {
                self.preferred_invite();
            }
            self.redraw();
        }
        if !self.writing() && Instant::now() >= self.refresh {
            self.refresh = Instant::now() + Duration::from_secs(3);
            if matches!(
                self.page,
                Page::Home
                    | Page::Account
                    | Page::Add
                    | Page::Invite(..)
                    | Page::Consent
                    | Page::Devices
                    | Page::Device(_)
                    | Page::Revoke(_)
            ) && self.account_pending.is_none()
            {
                self.host(HostAction::Status, None);
            }
            if matches!(
                self.page,
                Page::Home | Page::Lan | Page::Tailnet | Page::Addresses(_) | Page::NativeCode(..)
            ) && self.native_pending.is_none()
            {
                self.native_request(vec!["status".into()], None);
            }
            if matches!(
                self.page,
                Page::Home | Page::PairedPeers | Page::PairedPeer(_) | Page::RevokePeer(_)
            ) && self.peers_pending.is_none()
            {
                self.peers_request(vec!["peers".into()]);
            }
        }
        changed
    }
    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        let cols = width.saturating_sub(4).max(1);
        let addresses = |id: &str| {
            self.native
                .iter()
                .flat_map(|s| &s.types)
                .filter(|l| l.id == id)
                .flat_map(|l| &l.routes)
                .filter_map(|r| {
                    let host = display_host(&r.address)?;
                    Some(match r.interface.as_deref() {
                        Some(name) if !name.is_empty() => format!("{name}  {host}"),
                        _ => host.to_owned(),
                    })
                })
                .flat_map(|line| wrap(&line, cols))
                .collect::<Vec<_>>()
        };
        let (title, mut body, hint) = match &self.page {
            Page::Name(name) => (
                t("Computer name"),
                wrap(name, cols),
                t("Enter save · Esc cancel"),
            ),
            Page::Edit(key, value) => (
                if *key == "allow" {
                    t("Allowed node or tag")
                } else {
                    t("Backend (system or node hostname)")
                },
                wrap(value, cols),
                t("Enter save · Esc cancel"),
            ),
            Page::Reset => (
                t("Revoke all local pairings"),
                wrap(
                    t("Disconnect LAN and Tailscale terminals and require pairing again?"),
                    cols,
                ),
                t("y confirm · Esc cancel"),
            ),
            Page::Addresses(id) => (link_label(id), addresses(id), t("Esc back")),
            Page::Invite(invite, true) => {
                let mut body = Vec::new();
                if let Ok(code) = qrcode::QrCode::new(invite.qr_payload.as_bytes())
                    && code.width() + 8 <= cols
                    && (code.width() + 8).div_ceil(2) + 2 <= rows
                {
                    let n = code.width() as isize;
                    let dark = |x: isize, y: isize| {
                        x >= 0
                            && y >= 0
                            && x < n
                            && y < n
                            && code[(x as usize, y as usize)] == qrcode::Color::Dark
                    };
                    for y in (-4..n + 4).step_by(2) {
                        let mut line = String::new();
                        for x in -4..n + 4 {
                            line.push(match (dark(x, y), dark(x, y + 1)) {
                                (true, true) => '█',
                                (true, false) => '▀',
                                (false, true) => '▄',
                                _ => ' ',
                            });
                        }
                        body.push(format!("\x1b[30;107m{line}\x1b[0m"));
                    }
                    return bordered(
                        &body,
                        width,
                        None,
                        &p.border,
                        Some(t("Account invitation")),
                        Some(t("Esc back")),
                    );
                } else {
                    body = wrap(t("Enlarge the terminal to show the QR code."), cols);
                }
                (t("Account invitation"), body, t("Esc back"))
            }
            _ => return self.list.render(width, rows, p),
        };
        if let Some(e) = &self.error {
            body.extend(wrap(t(e), cols))
        }
        confirm_panel(title, &body, &[], 0, hint, width, p)
    }
}

#[cfg(test)]
mod tests;
