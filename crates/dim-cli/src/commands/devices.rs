use crate::{
    Result,
    args::Options,
    client,
    commands::sharing,
    model::{
        session::{Command as SessionCommand, SessionPort, Update},
        view::ViewSnapshot,
    },
    session_host::SessionHost,
};
use dim_client::Client;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf, process::Stdio, sync::Arc, time::Duration};

const RECENT_LIMIT: usize = 20;
const PROJECT_LIMIT: usize = 10;
const CATALOG_LIMIT: usize = 200;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    runtime::Handle,
};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct MethodState {
    pub id: String,
    pub available: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Picker {
    pub devices: Vec<Device>,
    pub methods: Vec<String>,
    #[serde(default)]
    pub method_states: Vec<MethodState>,
}

impl Picker {
    pub(crate) fn resolved_method_states(&self) -> Vec<MethodState> {
        if !self.method_states.is_empty() {
            return self.method_states.clone();
        }
        self.methods
            .iter()
            .map(|id| MethodState {
                id: id.clone(),
                available: true,
                reason: None,
            })
            .collect()
    }
}

pub(crate) fn tailscale_method_reason(reason: &str) -> String {
    match reason {
        "tailscaled-unavailable" => crate::ui::i18n::t("Tailscale is not running").to_owned(),
        "tailnet-not-ready" => crate::ui::i18n::t("Sign in to Tailscale").to_owned(),
        "node-key-expired" => crate::ui::i18n::t("Tailscale node key expired").to_owned(),
        "tsnet-auth-required" => crate::ui::i18n::t("Set TS_AUTHKEY for embedded node").to_owned(),
        other => crate::sanitize::safe_line(other),
    }
}

pub(crate) fn format_tailscale_connect_error(reason: Option<&str>, raw: &str) -> String {
    let token = reason.or_else(|| {
        let trimmed = raw.trim();
        matches!(
            trimmed,
            "tailscaled-unavailable"
                | "node-key-expired"
                | "tailnet-not-ready"
                | "tsnet-auth-required"
                | "sharing-disabled"
                | "needs-config"
                | "pin-mismatch"
        )
        .then_some(trimmed)
    });
    match token {
        Some("tailscaled-unavailable") => crate::ui::i18n::t(
            "This computer: Tailscale is not running. Start Tailscale (tailscaled) or configure an embedded backend with dimcode share tailscale backend <hostname>.",
        )
        .to_owned(),
        Some("node-key-expired") => crate::ui::i18n::t(
            "This computer: Tailscale node key expired. Run tailscale up to renew it.",
        )
        .to_owned(),
        Some("tailnet-not-ready") => crate::ui::i18n::t(
            "This computer: Tailscale is not signed in. Run tailscale up, or set TS_AUTHKEY for an embedded node.",
        )
        .to_owned(),
        Some("tsnet-auth-required") => crate::ui::i18n::t(
            "This computer: embedded Tailscale node needs TS_AUTHKEY to sign in.",
        )
        .to_owned(),
        Some("tailscale-ipv6-unsupported") => crate::ui::i18n::t(
            "This computer: enter the other computer's MagicDNS name instead of a raw Tailscale IPv6 address.",
        )
        .to_owned(),
        Some("tailscale-invalid-address") => crate::ui::i18n::t(
            "This computer: enter a Tailscale MagicDNS name or IPv4 address (for example, host.tailnet.ts.net or 100.x.y.z).",
        )
        .to_owned(),
        Some("sharing-disabled") => crate::ui::i18n::t(
            "Other computer: Tailscale sharing is off. Run dimcode share enable and dimcode share method tailscale on.",
        )
        .to_owned(),
        Some("needs-config") => crate::ui::i18n::t(
            "Other computer: allow this computer with dimcode share tailscale allow <this node or tag>.",
        )
        .to_owned(),
        Some("pin-mismatch") => crate::ui::i18n::t(
            "Other computer: saved computer identity changed. Press Ctrl+X on the computer to forget its pairing, then pair again.",
        )
        .to_owned(),
        Some("tailscale-incompatible") => crate::ui::i18n::t(
            "Other computer: incompatible Dim sharing version. Update dimcode on both computers.",
        )
        .to_owned(),
        Some("tailscale-host-not-found") => crate::ui::i18n::t(
            "Other computer: Tailscale host not found. Check its MagicDNS name or IPv4 address and ensure both computers are on the same tailnet.",
        )
        .to_owned(),
        Some("tailscale-unreachable") => crate::ui::i18n::t(
            "Other computer: could not connect over Tailscale. On the other computer, run dimcode share enable, dimcode share method tailscale on, and dimcode share tailscale allow <this node or tag>.",
        )
        .to_owned(),
        _ => crate::sanitize::safe_line(crate::ui::i18n::t(raw)),
    }
}

pub(crate) fn link_label(kind: &str) -> &str {
    match kind {
        "lan" => "LAN",
        "tailscale" => "Tailscale",
        "rcp" => crate::ui::i18n::t("Dim account remote access"),
        other => other,
    }
}

pub(crate) fn display_ip(endpoint: &str) -> Option<&str> {
    if endpoint.chars().any(char::is_control) {
        return None;
    }
    let host = if let Some(bracketed) = endpoint.strip_prefix('[') {
        bracketed.split_once(']')?.0
    } else if endpoint.matches(':').count() == 1 {
        endpoint.split_once(':')?.0
    } else {
        endpoint
    };
    let ip = host.split_once('%').map_or(host, |(ip, _)| ip);
    ip.parse::<std::net::IpAddr>().ok().map(|_| host)
}

pub(crate) fn display_host(endpoint: &str) -> Option<&str> {
    if let Some(ip) = display_ip(endpoint) {
        return Some(ip);
    }
    if endpoint.chars().any(char::is_control) {
        return None;
    }
    let host = endpoint.trim_end_matches('.');
    (!host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')))
    .then_some(host)
}

#[derive(Deserialize)]
pub(crate) struct DeviceRoute {
    #[serde(rename = "type")]
    pub kind: String,
    pub endpoint: String,
}

impl DeviceRoute {
    pub fn address(&self) -> String {
        format!("{}://{}", self.kind, self.endpoint)
    }
}

#[derive(Deserialize)]
pub(crate) struct Device {
    pub label: String,
    pub routes: Vec<DeviceRoute>,
    pub verified: bool,
    #[serde(default, rename = "localPairing")]
    pub local_pairing: bool,
    pub identity: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Devices {
    pub options: Options,
    pub runtime: Handle,
    local_workspace: String,
}

#[derive(Debug)]
pub(crate) struct Pairing(String);
impl std::fmt::Display for Pairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Pairing {}

#[derive(Debug)]
pub(crate) struct TunnelError {
    pub message: String,
    pub reason: Option<String>,
}
impl std::fmt::Display for TunnelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for TunnelError {}

#[derive(Deserialize)]
#[serde(untagged)]
enum TunnelReply {
    Ready(Remote),
    Pair {
        pairing: String,
    },
    Error {
        error: String,
        #[serde(default)]
        reason: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Remote {
    name: String,
    address: String,
    identity: String,
    endpoint: PathBuf,
    working_directory: String,
}

pub(crate) struct Target {
    pub name: String,
    pub id: String,
    pub address: Option<String>,
    options: Options,
    pub(crate) config: dim_client::ConnectionConfig,
    pub(crate) instance: String,
    pub(crate) runtime: Handle,
    _lifetime: Option<ChildStdin>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Session {
    pub session_id: String,
    pub title: Option<String>,
    pub cwd: String,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub updated_at: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspaceProject {
    pub cwd: String,
    #[serde(default)]
    pub session_count: u64,
    #[serde(default)]
    pub non_acp_session_count: Option<u64>,
    pub latest_updated_at: u64,
}

impl WorkspaceProject {
    pub(crate) fn visible_session_count(&self) -> u64 {
        self.non_acp_session_count.unwrap_or(self.session_count)
    }
}

#[derive(Deserialize)]
struct WorkspaceSummariesPage {
    workspaces: Vec<WorkspaceProject>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecentSession {
    pub session_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub preview: Option<String>,
    pub cwd: String,
    pub updated_at: u64,
}

#[derive(Deserialize)]
struct CatalogPage {
    sessions: Vec<RecentSession>,
}

#[derive(Serialize)]
struct EmptyParams {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CatalogRequest {
    limit: usize,
    with_preview: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
}

#[derive(Serialize)]
struct WorkspaceSummariesRequest {
    limit: usize,
}

#[derive(Clone)]
pub(crate) struct OverviewSession {
    pub session_id: String,
    pub title: Option<String>,
    pub preview: Option<String>,
    pub cwd: String,
    pub updated_at: Option<u64>,
    pub active: bool,
}

pub(crate) struct Overview {
    pub active_count: usize,
    pub projects: Vec<WorkspaceProject>,
    pub sessions: Vec<OverviewSession>,
    pub recent_error: Option<String>,
}

pub(crate) struct ProjectOverview {
    pub cwd: String,
    pub sessions: Vec<OverviewSession>,
    pub recent_error: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Directories {
    pub path: Option<String>,
    pub parent: Option<String>,
    pub directories: Vec<Directory>,
}

#[derive(Deserialize)]
pub(crate) struct Directory {
    pub name: String,
    pub path: String,
}

impl Devices {
    pub fn new(options: Options) -> Self {
        Self {
            local_workspace: options.local_workspace(),
            options,
            runtime: Handle::current(),
        }
    }

    pub async fn list(&self, discover: bool) -> Result<Picker> {
        let output = Command::from(sharing::command(&self.options.home)?)
            .args([if discover { "discover" } else { "known" }, "--picker"])
            .kill_on_drop(true)
            .output()
            .await?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    pub async fn forget(&self, identity: &str) -> Result<()> {
        let output = Command::from(sharing::command(&self.options.home)?)
            .args(["forget", &format!("id://{identity}")])
            .output()
            .await?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }
        Ok(())
    }

    pub async fn connect(
        &self,
        address: Option<String>,
        code: String,
        remember: bool,
        identity: Option<String>,
    ) -> Result<Arc<Target>> {
        let mut options = self.options.clone();
        let mut lifetime = None;
        let (name, id, route, workspace, endpoint) = if let Some(address) = address {
            #[derive(Serialize)]
            #[serde(rename_all = "camelCase")]
            struct TunnelRequest {
                identity: Option<String>,
                code: String,
                remember: bool,
                structured_error: bool,
            }
            let mut child = Command::from(sharing::command(&options.home)?)
                .args(["tunnel", &address])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            let mut input = child.stdin.take().expect("piped input");
            let mut bytes = serde_json::to_vec(&TunnelRequest {
                code,
                remember,
                identity,
                structured_error: true,
            })?;
            bytes.push(b'\n');
            input.write_all(&bytes).await?;
            let out = child.stdout.take().expect("piped output");
            let mut stderr = child.stderr.take().expect("piped errors");
            let ended = tokio::spawn(async move {
                let mut message = String::new();
                let _ = stderr.read_to_string(&mut message).await;
                let _ = child.wait().await;
                message
            });
            let mut line = String::new();
            if tokio::time::timeout(
                Duration::from_secs(30),
                BufReader::new(out).read_line(&mut line),
            )
            .await??
                == 0
            {
                drop(input);
                return Err(ended.await?.trim().to_owned().into());
            }
            let remote = match serde_json::from_str(&line)? {
                TunnelReply::Ready(remote) => remote,
                TunnelReply::Pair { pairing } => {
                    drop(input);
                    return Err(Box::new(Pairing(pairing)));
                }
                TunnelReply::Error { error, reason } => {
                    drop(input);
                    return Err(Box::new(TunnelError {
                        message: error,
                        reason,
                    }));
                }
            };
            lifetime = Some(input);
            (
                remote.name,
                remote.identity,
                Some(remote.address),
                remote.working_directory,
                Some(remote.endpoint),
            )
        } else {
            (
                "This computer".into(),
                "local".into(),
                None,
                self.local_workspace.clone(),
                None,
            )
        };
        options.select_workspace(workspace, endpoint);
        let locale = crate::ui::i18n::interface_locale(&options.home);
        let link = client::connect_inner(&options, true, locale)
            .await?
            .ok_or("Computer is unavailable")?;
        Ok(Arc::new(Target {
            name: crate::sanitize::safe_line(&name),
            id,
            address: route,
            options,
            instance: link.client.instance_id().into(),
            config: link.client.connection_config().clone(),
            runtime: self.runtime.clone(),
            _lifetime: lifetime,
        }))
    }

    pub fn initial(&self, client: &Client) -> Arc<Target> {
        let remote = self.options.endpoint.is_some();
        let read = |key| std::env::var(key).ok();
        Arc::new(Target {
            name: if remote {
                read("DIMCODE_TERMINAL_NAME")
                    .map(|name| crate::sanitize::safe_line(&name))
                    .unwrap_or_else(|| "Remote computer".into())
            } else {
                "This computer".into()
            },
            id: if remote {
                read("DIMCODE_TERMINAL_ID").unwrap_or_else(|| client.instance_id().into())
            } else {
                "local".into()
            },
            address: remote.then(|| read("DIMCODE_TERMINAL_ADDRESS")).flatten(),
            options: self.options.clone(),
            instance: client.instance_id().into(),
            config: client.connection_config().clone(),
            runtime: self.runtime.clone(),
            _lifetime: None,
        })
    }
}

impl Target {
    #[cfg(test)]
    pub(crate) fn for_test(
        name: String,
        id: String,
        address: Option<String>,
        options: Options,
        config: dim_client::ConnectionConfig,
        runtime: Handle,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            id,
            address,
            options,
            config,
            instance: "inst-1".into(),
            runtime,
            _lifetime: None,
        })
    }

    pub(crate) fn keyboard_dir(&self) -> &std::path::Path {
        self.options.launch_dir()
    }

    pub async fn overview(&self) -> Result<Overview> {
        let mut client = Client::connect(&self.config).await?;
        let active: Vec<Session> = client
            .typed("session.active", serde_json::to_value(EmptyParams {})?)
            .await?;
        let active_count = active.len();
        let projects = if client.offers("session.workspace.summaries") {
            match client
                .typed::<WorkspaceSummariesPage>(
                    "session.workspace.summaries",
                    serde_json::to_value(WorkspaceSummariesRequest {
                        limit: CATALOG_LIMIT,
                    })?,
                )
                .await
            {
                Ok(page) => normalize_projects(page.workspaces),
                Err(_) => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let limit = (RECENT_LIMIT + active.len()).min(CATALOG_LIMIT);
        let (recent, recent_error) = match client
            .typed::<CatalogPage>(
                "session.catalog",
                serde_json::to_value(CatalogRequest {
                    limit,
                    with_preview: true,
                    cwd: None,
                })?,
            )
            .await
        {
            Ok(page) => (page.sessions, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let mut overview = merge_overview(active, recent, recent_error);
        overview.active_count = active_count;
        overview.projects = projects;
        Ok(overview)
    }

    pub async fn project_sessions(&self, cwd: String) -> Result<ProjectOverview> {
        let mut client = Client::connect(&self.config).await?;
        let active: Vec<Session> = client
            .typed::<Vec<Session>>("session.active", serde_json::to_value(EmptyParams {})?)
            .await?
            .into_iter()
            .filter(|session| session.cwd == cwd)
            .collect();
        let limit = (RECENT_LIMIT + active.len()).min(CATALOG_LIMIT);
        let (recent, recent_error) = match client
            .typed::<CatalogPage>(
                "session.catalog",
                serde_json::to_value(CatalogRequest {
                    limit,
                    with_preview: true,
                    cwd: Some(cwd.clone()),
                })?,
            )
            .await
        {
            Ok(page) => (page.sessions, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let merged = merge_overview(active, recent, recent_error);
        Ok(ProjectOverview {
            cwd,
            sessions: merged.sessions,
            recent_error: merged.recent_error,
        })
    }

    pub async fn active(&self) -> Result<Vec<Session>> {
        let mut client = Client::connect(&self.config).await?;
        let mut active: Vec<Session> = client
            .typed("session.active", serde_json::to_value(EmptyParams {})?)
            .await?;
        sort_active_sessions(&mut active);
        Ok(active)
    }

    pub async fn directories(&self, path: Option<String>) -> Result<Directories> {
        Directories::read(&mut Client::connect(&self.config).await?, path).await
    }

    pub async fn open(self: Arc<Self>, cwd: String, session: Option<String>) -> Result<Prepared> {
        let mut options = self.options.clone();
        options.select_workspace(cwd.clone(), options.endpoint.clone());
        options.resume = session.clone();
        let client =
            Client::connect_with_features(&self.config, &[dim_agent_types::SESSION_LAGGED_FEATURE])
                .await?;
        let locale = crate::ui::i18n::interface_locale(&options.home);
        let host = SessionHost::start(options, client, locale.code(), None);
        let mut view = Prepared {
            target: self,
            cwd,
            session,
            host,
            updates: Vec::new(),
        };
        if view.session.is_some() {
            view.wait_for_history(None).await?;
        }
        Ok(view)
    }
}

pub(crate) fn normalize_projects(mut projects: Vec<WorkspaceProject>) -> Vec<WorkspaceProject> {
    projects.retain(|project| project.visible_session_count() > 0);
    projects.sort_by(|left, right| {
        right
            .latest_updated_at
            .cmp(&left.latest_updated_at)
            .then_with(|| left.cwd.cmp(&right.cwd))
    });
    projects.truncate(PROJECT_LIMIT);
    projects
}

pub(crate) fn sort_active_sessions(sessions: &mut [Session]) {
    sessions.sort_by(|left, right| match (left.updated_at, right.updated_at) {
        (Some(left_time), Some(right_time)) => right_time
            .cmp(&left_time)
            .then_with(|| left.session_id.cmp(&right.session_id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
}

fn merge_overview(
    active: Vec<Session>,
    recent: Vec<RecentSession>,
    recent_error: Option<String>,
) -> Overview {
    let active_count = active.len();
    let mut catalog: HashMap<String, RecentSession> = recent
        .into_iter()
        .map(|row| (row.session_id.clone(), row))
        .collect();
    let mut sessions = Vec::with_capacity(active.len() + catalog.len());
    for session in active {
        let fallback = catalog.remove(&session.session_id);
        sessions.push(OverviewSession {
            session_id: session.session_id,
            title: session
                .title
                .or_else(|| fallback.as_ref().and_then(|row| row.title.clone())),
            preview: fallback.and_then(|row| row.preview),
            cwd: session.cwd,
            updated_at: session.updated_at,
            active: true,
        });
    }
    let mut recent: Vec<RecentSession> = catalog.into_values().collect();
    recent.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    sessions.extend(
        recent
            .into_iter()
            .take(RECENT_LIMIT)
            .map(|row| OverviewSession {
                session_id: row.session_id,
                title: row.title,
                preview: row.preview,
                cwd: row.cwd,
                updated_at: Some(row.updated_at),
                active: false,
            }),
    );
    sessions.sort_by(|left, right| match (left.updated_at, right.updated_at) {
        (Some(left_time), Some(right_time)) => right_time
            .cmp(&left_time)
            .then_with(|| left.session_id.cmp(&right.session_id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    Overview {
        active_count,
        projects: Vec::new(),
        sessions,
        recent_error,
    }
}

pub(crate) struct Prepared {
    pub target: Arc<Target>,
    pub cwd: String,
    pub session: Option<String>,
    pub host: SessionHost,
    pub updates: Vec<Update>,
}

impl Prepared {
    pub fn snapshot(&self) -> Option<&ViewSnapshot> {
        self.updates.iter().rev().find_map(|update| match update {
            Update::Snapshot(snapshot) => Some(snapshot.as_ref()),
            _ => None,
        })
    }

    pub async fn focus(mut self, line: String) -> Result<Self> {
        let available = self
            .snapshot()
            .is_some_and(|s| s.lines.iter().any(|l| l.id == line));
        if !available {
            return Err(format!("The draft's line is unavailable: {line}").into());
        }
        self.host.send(SessionCommand::FocusLine(line.clone()));
        self.wait_for_history(Some(&line)).await?;
        Ok(self)
    }

    async fn wait_for_history(&mut self, line: Option<&str>) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let batch = self.host.drain();
                for update in &batch {
                    match update {
                        Update::Failed(error)
                        | Update::StartupFailed { message: error, .. }
                        | Update::Shutdown { reason: error } => return Err(error.clone().into()),
                        _ => {}
                    }
                }
                self.updates.extend(batch);
                if let Some(s) = self.snapshot()
                    && self.session.as_deref() == Some(s.session_id.as_str())
                    && line.is_none_or(|line| line == s.focus)
                {
                    if let Some(error) = &s.window_error {
                        return Err(error.clone().into());
                    }
                    if s.history_complete {
                        return Ok(());
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| "Timed out opening session history")?
    }
}

impl Directories {
    pub async fn read(client: &mut Client, path: Option<String>) -> Result<Self> {
        #[derive(Serialize)]
        struct Request {
            path: Option<String>,
        }
        client
            .typed(
                "workspace.files.directories",
                serde_json::to_value(Request { path })?,
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(session_id: &str, cwd: &str, updated_at: Option<u64>) -> Session {
        Session {
            session_id: session_id.into(),
            title: None,
            cwd: cwd.into(),
            running: false,
            updated_at,
        }
    }

    fn recent(session_id: &str, cwd: &str, updated_at: u64) -> RecentSession {
        RecentSession {
            session_id: session_id.into(),
            title: None,
            preview: None,
            cwd: cwd.into(),
            updated_at,
        }
    }

    #[test]
    fn untimed_active_rows_keep_the_active_reply_order() {
        let overview = merge_overview(
            vec![open("z", "/a", None), open("a", "/b", None)],
            Vec::new(),
            None,
        );
        assert_eq!(
            overview
                .sessions
                .iter()
                .map(|session| session.session_id.as_str())
                .collect::<Vec<_>>(),
            ["z", "a"]
        );
        assert!(overview.sessions.iter().all(|session| session.active));
        assert_eq!(overview.active_count, 2);
    }

    #[test]
    fn timed_rows_precede_untimed_active_rows_in_active_order() {
        let overview = merge_overview(
            vec![
                open("b", "/a", None),
                open("a", "/b", Some(20)),
                open("c", "/c", None),
            ],
            vec![recent("d", "/d", 30)],
            None,
        );
        assert_eq!(
            overview
                .sessions
                .iter()
                .map(|session| session.session_id.as_str())
                .collect::<Vec<_>>(),
            ["d", "a", "b", "c"]
        );
    }

    #[test]
    fn projects_are_capped_at_ten_sorted_by_latest_activity_and_drop_zero_count() {
        let input: Vec<WorkspaceProject> = (0..13)
            .map(|index| WorkspaceProject {
                cwd: format!("/work/p{index:02}"),
                session_count: if index == 12 { 2 } else { index as u64 + 1 },
                non_acp_session_count: Some(if index == 12 { 0 } else { index as u64 + 1 }),
                latest_updated_at: if index == 12 {
                    9999
                } else {
                    100 + index as u64
                },
            })
            .collect();
        let projects = normalize_projects(input);
        assert_eq!(projects.len(), 10);
        assert_eq!(projects[0].cwd, "/work/p11");
        assert_eq!(projects[9].cwd, "/work/p02");
        assert!(projects.iter().all(|project| project.cwd != "/work/p12"));
    }

    #[test]
    fn session_decodes_running_flag_and_defaults_to_false() {
        let running: Session = serde_json::from_str(
            r#"{"sessionId":"s1","title":"Build","cwd":"/work","running":true,"updatedAt":42}"#,
        )
        .unwrap();
        assert!(running.running);
        assert_eq!(running.updated_at, Some(42));

        let legacy: Session =
            serde_json::from_str(r#"{"sessionId":"s2","title":null,"cwd":"/work"}"#).unwrap();
        assert!(!legacy.running);
        assert_eq!(legacy.updated_at, None);
    }

    #[test]
    fn picker_preserves_method_states_and_falls_back_for_legacy_helper() {
        let rich: Picker = serde_json::from_str(
            r#"{"devices":[],"methods":["lan","tailscale"],"methodStates":[{"id":"lan","available":true},{"id":"tailscale","available":false,"reason":"tailscaled-unavailable"}]}"#,
        )
        .unwrap();
        assert_eq!(
            rich.resolved_method_states(),
            vec![
                MethodState {
                    id: "lan".into(),
                    available: true,
                    reason: None,
                },
                MethodState {
                    id: "tailscale".into(),
                    available: false,
                    reason: Some("tailscaled-unavailable".into()),
                },
            ]
        );

        let legacy: Picker =
            serde_json::from_str(r#"{"devices":[],"methods":["lan","tailscale"]}"#).unwrap();
        assert_eq!(legacy.resolved_method_states().len(), 2);
        assert!(legacy.resolved_method_states().iter().all(|m| m.available));
    }

    #[test]
    fn tailscale_connect_errors_map_fixed_reason_tokens() {
        let local_down =
            format_tailscale_connect_error(Some("tailscaled-unavailable"), "arbitrary message");
        assert!(local_down.starts_with("This computer:"));
        assert!(local_down.contains("tailscaled"));

        let legacy_bare_token = format_tailscale_connect_error(None, "tailnet-not-ready");
        assert!(legacy_bare_token.starts_with("This computer:"));
        assert!(legacy_bare_token.contains("tailscale up"));

        let ipv6 =
            format_tailscale_connect_error(Some("tailscale-ipv6-unsupported"), "reworded text");
        assert!(ipv6.starts_with("This computer:"));
        assert!(ipv6.contains("MagicDNS"));

        let remote_refused =
            format_tailscale_connect_error(Some("tailscale-unreachable"), "reworded text");
        assert!(remote_refused.starts_with("Other computer:"));
        assert!(remote_refused.contains("dimcode share enable"));
        assert!(remote_refused.contains("share method tailscale on"));
        assert!(remote_refused.contains("share tailscale allow"));

        let remote_needs_config =
            format_tailscale_connect_error(Some("needs-config"), "reworded text");
        assert!(remote_needs_config.starts_with("Other computer:"));
        assert!(remote_needs_config.contains("share tailscale allow"));

        let raw_passthrough = format_tailscale_connect_error(None, "custom helper error");
        assert_eq!(raw_passthrough, "custom helper error");

        let parsed: TunnelReply =
            serde_json::from_str(r#"{"error":"dial failed","reason":"tailscale-unreachable"}"#)
                .unwrap();
        assert!(matches!(
            parsed,
            TunnelReply::Error {
                error,
                reason: Some(reason),
            } if error == "dial failed" && reason == "tailscale-unreachable"
        ));
    }
}
