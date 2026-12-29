use super::*;
use crate::ui::render::panel::strip_escapes;
use crate::ui::theme::palette::terminal_palette;
use crate::ui::theme::{Appearance, ColorMode};

fn status() -> Status {
    Status {
        name: "office-pc".into(),
        enabled: true,
        lan_enabled: true,
        tailnet_enabled: false,
        tailnet_config: Default::default(),
        types: vec![crate::commands::sharing::LinkStatus {
            id: "lan".into(),
            state: "ready".into(),
            routes: vec![
                crate::commands::sharing::LinkRoute {
                    address: "192.168.1.42:7443".into(),
                    interface: Some("eth0".into()),
                },
                crate::commands::sharing::LinkRoute {
                    address: "192.168.2.42:7443".into(),
                    interface: Some("docker0".into()),
                },
            ],
            error: None,
        }],
        error: None,
    }
}

fn drawn(panel: &RemoteAccess, width: usize) -> String {
    let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
    panel
        .render(width, 24, &palette)
        .iter()
        .map(|row| strip_escapes(row))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_settings_page_keeps_the_token_and_addresses_out_of_the_hint() {
    let drawn = drawn(&RemoteAccess::fixture(status()), 80);
    assert!(!drawn.contains("DIM1-"), "{drawn}");
    assert!(!drawn.contains("192.168.1.42:7443"), "{drawn}");
    assert!(!drawn.contains("192.168.2.42:7443"), "{drawn}");
    assert!(drawn.contains("LAN"), "{drawn}");
}

#[test]
fn returning_from_the_name_editor_shows_the_latest_toggle_state() {
    let mut panel = RemoteAccess::fixture(status());
    let key = |code| KeyEvent::new(code, crate::ui::terminal::Modifiers::NONE);
    panel.handle_key(key(KeyCode::Enter));
    panel.handle_key(key(KeyCode::Down));
    panel.handle_key(key(KeyCode::Enter));
    let (tx, rx) = channel();
    panel.native_pending = Some((rx, false));
    let mut disabled = status();
    disabled.enabled = false;
    disabled.lan_enabled = false;
    disabled.types.clear();
    assert!(tx.send(Ok(Reply::Native(disabled))).is_ok());
    assert!(panel.tick());
    assert!(drawn(&panel, 80).contains("Enter save"));
    panel.handle_key(key(KeyCode::Esc));
    let screen = drawn(&panel, 80);
    assert!(
        screen
            .lines()
            .any(|line| line.contains("Allow connections") && line.contains("off")),
        "{screen}"
    );
    assert!(!screen.contains("New pairing code"), "{screen}");
}

#[test]
fn a_status_reply_keeps_the_open_tailscale_menu_and_its_keyboard_actions() {
    let mut initial = status();
    initial.types[0].id = "tailscale".into();
    let mut panel = RemoteAccess::fixture(initial);
    let (tx, rx) = channel();
    panel.native_pending = Some((rx, false));
    panel.route(Page::Tailnet, Some("backend"));
    let mut latest = status();
    latest.types[0].id = "tailscale".into();
    assert!(tx.send(Ok(Reply::Native(latest))).is_ok());
    assert!(panel.tick());
    assert!(drawn(&panel, 80).contains("Allowed node or tag"));
    panel.handle_key(KeyEvent::new(
        KeyCode::Enter,
        crate::ui::terminal::Modifiers::NONE,
    ));
    assert!(drawn(&panel, 80).contains("Backend (system or node hostname)"));
}

#[test]
fn the_code_page_shows_the_code_and_its_limits() {
    let mut panel = RemoteAccess::fixture(status());
    panel.route(
        Page::NativeCode(
            "lan",
            PairingCode {
                code: "9K7M-4F82-YRTH".into(),
                expires_at: jiff::Timestamp::MAX,
            },
        ),
        None,
    );
    let screen = drawn(&panel, 80);
    assert!(screen.contains("9K7M-4F82-YRTH"), "{screen}");
    assert!(screen.contains("five minutes"), "{screen}");
    if let Page::NativeCode(_, code) = &mut panel.page {
        code.expires_at = jiff::Timestamp::MIN;
    }
    assert!(panel.tick());
    let screen = drawn(&panel, 80);
    assert!(screen.contains("Pairing code expired."), "{screen}");
    assert!(!screen.contains("9K7M-4F82-YRTH"));
}

#[test]
fn the_addresses_page_lists_every_address_on_its_own_row() {
    let mut panel = RemoteAccess::fixture(status());
    panel.page = Page::Addresses("lan");
    let drawn = drawn(&panel, 80);
    assert!(!drawn.contains(":7443"), "{drawn}");
    assert!(drawn.contains("192.168.1.42"), "{drawn}");
    assert!(drawn.contains("192.168.2.42"), "{drawn}");
    assert!(drawn.contains("eth0"), "{drawn}");
    assert!(drawn.contains("docker0"), "{drawn}");
}

#[test]
fn the_authorized_devices_page_states_that_it_lists_account_authorizations_only() {
    let mut panel = RemoteAccess::fixture(status());
    panel.route(Page::Devices, None);
    let screen = drawn(&panel, 80);
    assert!(screen.contains("Dim-account"), "{screen}");
    assert!(screen.contains("LAN and Tailscale"), "{screen}");
    assert!(screen.contains("No authorized devices"), "{screen}");
}

#[test]
fn a_narrow_panel_keeps_the_ipv6_address_readable() {
    let endpoint = "[fd7a:115c:a1e0:ab12:4843:cd96:6260:1]:7443";
    let mut status = status();
    status.types[0].routes = vec![crate::commands::sharing::LinkRoute {
        address: endpoint.into(),
        interface: None,
    }];
    let mut panel = RemoteAccess::fixture(status);
    panel.page = Page::Addresses("lan");
    let drawn = drawn(&panel, 40);
    let recoverable: String = drawn
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '[' | ']'))
        .collect();
    assert!(!drawn.contains("7443"), "{drawn}");
    assert!(
        recoverable.contains("fd7a:115c:a1e0:ab12:4843:cd96:6260:1"),
        "{drawn}"
    );
}
impl RemoteAccess {
    fn fixture(status: Status) -> Self {
        let mut panel = Self::empty(PathBuf::new(), Page::Home);
        panel.native = Some(status);
        panel.rebuild(None);
        panel
    }
}

#[test]
fn account_access_requests_login_then_explicit_consent() {
    let mut panel = RemoteAccess::fixture(status());
    panel.account = Some(Account {
        available: true,
        ..Default::default()
    });
    panel.route(Page::Home, Some("rcp"));
    let key = |c| KeyEvent::new(c, crate::ui::terminal::Modifiers::NONE);
    assert!(matches!(
        panel.handle_key(key(KeyCode::Char(' '))),
        Effect::RemoteAccessLogin
    ));
    panel.route(Page::AfterLogin, None);
    let (tx, rx) = channel();
    panel.account_pending = Some((rx, HostAction::Status));
    tx.send(Ok(Reply::Host(
        HostAction::Status,
        Account {
            available: true,
            owner: Some("current".into()),
            account: Some("Desk account".into()),
            ..Default::default()
        },
    )))
    .ok()
    .unwrap();
    assert!(panel.tick());
    assert!(drawn(&panel, 80).contains("Authorize and enable"));
    panel.handle_key(key(KeyCode::Esc));
    assert_eq!(panel.list.selected_id().as_deref(), Some("rcp"));
    assert!(!panel.on("rcp"));
    assert!(panel.on("lan"));
}

#[test]
fn expired_account_invitations_hide_the_code_and_revocation_defaults_to_cancel() {
    let mut panel = RemoteAccess::fixture(status());
    panel.route(
        Page::Invite(
            Invitation {
                pair_code: "fixture-code".into(),
                expires_at: jiff::Timestamp::MIN,
                qr_payload: "fixture-payload".into(),
            },
            true,
        ),
        None,
    );
    assert!(panel.tick());
    let text = drawn(&panel, 80);
    assert!(text.contains("Generate a new code"));
    assert!(!text.contains("fixture-code") && !text.contains("fixture-payload"));
    panel.devices = vec![
        Device {
            id: "stable-1".into(),
            label: "Desk-1".into(),
            generation: "first".into(),
        },
        Device {
            id: "stable-2".into(),
            label: "Desk-2".into(),
            generation: "second".into(),
        },
    ];
    panel.route(Page::Devices, Some("stable-2"));
    let key = |c| KeyEvent::new(c, crate::ui::terminal::Modifiers::NONE);
    for _ in 0..2 {
        panel.handle_key(key(KeyCode::Enter));
    }
    assert_eq!(panel.list.selected_id().as_deref(), Some("cancel"));
    panel.handle_key(key(KeyCode::Enter));
    assert!(drawn(&panel, 80).contains("Desk-2"));
    panel.handle_key(key(KeyCode::Esc));
    assert_eq!(panel.list.selected_id().as_deref(), Some("stable-2"));
    assert_eq!(panel.devices.len(), 2);
}

#[test]
fn switching_accounts_closes_the_previous_device_confirmation() {
    let mut panel = RemoteAccess::fixture(status());
    panel.account = Some(Account {
        owner: Some("first".into()),
        available: true,
        authorized: true,
        ..Default::default()
    });
    let d = Device {
        id: "device".into(),
        generation: "old".into(),
        label: "Previous device".into(),
    };
    panel.devices.push(d.clone());
    panel.route(Page::Revoke(d), Some("confirm"));
    let (tx, rx) = channel();
    panel.account_pending = Some((rx, HostAction::Status));
    assert!(
        tx.send(Ok(Reply::Host(
            HostAction::Status,
            Account {
                owner: Some("second".into()),
                available: true,
                ..Default::default()
            }
        )))
        .is_ok()
    );
    assert!(panel.tick());
    assert!(panel.devices.is_empty());
    assert_eq!(panel.list.selected_id().as_deref(), Some("rcp"));
    assert!(!drawn(&panel, 80).contains("Previous device"));
}

#[test]
fn account_invitation_remains_visible_after_viewing_other_authorizations() {
    let mut panel = RemoteAccess::fixture(status());
    panel.account = Some(Account {
        enabled: true,
        ..Default::default()
    });
    panel.route(
        Page::Invite(
            Invitation {
                pair_code: "current-invite".into(),
                expires_at: jiff::Timestamp::MAX,
                qr_payload: String::new(),
            },
            false,
        ),
        Some("devices"),
    );
    panel.devices.push(Device {
        id: "other".into(),
        label: "Earlier invite".into(),
        generation: "previous".into(),
    });
    panel.pick("devices");
    assert!(drawn(&panel, 80).contains("Earlier invite"));
    panel.back();
    assert!(drawn(&panel, 80).contains("current-invite"));
}

#[test]
fn adding_a_device_uses_the_available_method() {
    let home = tempfile::tempdir().unwrap();
    let mut panel = RemoteAccess::fixture(status());
    panel.home = home.path().into();
    panel.pick("add");
    assert!(
        panel
            .native_pending
            .as_ref()
            .is_some_and(|(_, writing)| *writing)
    );
    let mut panel = RemoteAccess::empty(home.path().into(), Page::Home);
    panel.account = Some(Account {
        owner: Some("current".into()),
        enabled: true,
        ..Default::default()
    });
    panel.pick("add");
    assert!(matches!(
        panel.account_pending,
        Some((_, HostAction::Invite))
    ));
}

#[test]
fn paired_computers_flow_lists_metadata_and_revokes_individual_peer() {
    let mut panel = RemoteAccess::fixture(status());
    let peers = vec![
        PairedPeer {
            id: "peer-lan".into(),
            name: "Work MacBook".into(),
            transport: "lan".into(),
            legacy: false,
            revoking: false,
            paired_at: Some("2026-12-29T01:00:00Z".into()),
            last_connected_at: Some("2026-12-29T05:15:00Z".into()),
            connected: true,
            active_connections: 1,
        },
        PairedPeer {
            id: "peer-ts".into(),
            name: "Build Box".into(),
            transport: "tailscale".into(),
            legacy: false,
            revoking: false,
            paired_at: Some("2026-12-28T10:00:00Z".into()),
            last_connected_at: None,
            connected: false,
            active_connections: 0,
        },
        PairedPeer {
            id: "legacy".into(),
            name: "Pre-upgrade pairings (shared credential)".into(),
            transport: "legacy".into(),
            legacy: true,
            revoking: false,
            paired_at: None,
            last_connected_at: Some("2026-12-27T08:00:00Z".into()),
            connected: false,
            active_connections: 0,
        },
    ];
    let (tx, rx) = channel();
    panel.peers_pending = Some((rx, false));
    tx.send(Ok(Reply::PairedPeers(peers.clone()))).unwrap();
    assert!(panel.tick());

    let home_screen = drawn(&panel, 80);
    assert!(home_screen.contains("Paired computers"), "{home_screen}");
    assert!(
        home_screen
            .lines()
            .any(|line| line.contains("Paired computers") && line.contains('3')),
        "{home_screen}"
    );

    panel.route(Page::PairedPeers, None);
    let list_screen = drawn(&panel, 80);
    assert!(list_screen.contains("Work MacBook"), "{list_screen}");
    assert!(list_screen.contains("LAN · Online"), "{list_screen}");
    assert!(list_screen.contains("Build Box"), "{list_screen}");
    assert!(list_screen.contains("Tailscale · Offline"), "{list_screen}");
    assert!(
        list_screen.contains("Pre-upgrade pairings"),
        "{list_screen}"
    );
    assert!(
        drawn(&panel, 100).contains("Pre-upgrade pairings (shared credential)"),
        "{}",
        drawn(&panel, 100)
    );

    let key = |c| KeyEvent::new(c, crate::ui::terminal::Modifiers::NONE);
    panel.handle_key(key(KeyCode::Enter));
    let detail_screen = drawn(&panel, 80);
    assert!(detail_screen.contains("Work MacBook"), "{detail_screen}");
    assert!(detail_screen.contains("Method: LAN"), "{detail_screen}");
    assert!(detail_screen.contains("Status: Online"), "{detail_screen}");
    assert!(
        detail_screen.contains("Paired: 2026-12-29 01:00 UTC"),
        "{detail_screen}"
    );
    assert!(
        detail_screen.contains("Last connected: 2026-12-29 05:15 UTC"),
        "{detail_screen}"
    );
    assert!(detail_screen.contains("Remove computer"), "{detail_screen}");

    panel.handle_key(key(KeyCode::Enter));
    assert_eq!(panel.list.selected_id().as_deref(), Some("cancel"));
    let confirm_screen = drawn(&panel, 120);
    assert!(
        confirm_screen.contains("Remove computer?"),
        "{confirm_screen}"
    );
    assert!(
        confirm_screen.contains("Other paired computers stay connected"),
        "{confirm_screen}"
    );

    let remaining = peers[1..].to_vec();
    let (rtx, rrx) = channel();
    panel.peers_pending = Some((rrx, true));
    rtx.send(Ok(Reply::RevokedPeer(RevokePeerResult {
        revoked: true,
        id: "peer-lan".into(),
        name: "Work MacBook".into(),
        legacy: false,
        peers: remaining,
    })))
    .unwrap();
    assert!(panel.tick());

    let after_screen = drawn(&panel, 100);
    assert!(!after_screen.contains("Work MacBook"), "{after_screen}");
    assert!(after_screen.contains("Build Box"), "{after_screen}");
    assert!(
        after_screen.contains("Pre-upgrade pairings (shared credential)"),
        "{after_screen}"
    );
}

#[test]
fn legacy_paired_computer_uses_localized_label_in_zh_cn() {
    let previous = crate::ui::i18n::active();
    crate::ui::i18n::set(crate::locale::Locale::ZhCn);
    let mut panel = RemoteAccess::fixture(status());
    panel.paired_peers = vec![PairedPeer {
        id: "legacy".into(),
        name: "Pre-upgrade pairings (shared credential)".into(),
        transport: "legacy".into(),
        legacy: true,
        revoking: false,
        paired_at: None,
        last_connected_at: None,
        connected: false,
        active_connections: 0,
    }];
    panel.paired_peers_loaded = true;
    panel.route(Page::PairedPeers, None);
    let screen = drawn(&panel, 80);
    crate::ui::i18n::set(previous);
    assert!(screen.contains("升级前的配对（共用凭据）"), "{screen}");
    assert!(screen.contains("局域网 / Tailscale"), "{screen}");
}

#[test]
fn paired_computer_revoke_error_survives_background_peer_refresh() {
    let mut panel = RemoteAccess::fixture(status());
    let peer = PairedPeer {
        id: "peer-stuck".into(),
        name: "Stuck Laptop".into(),
        transport: "lan".into(),
        legacy: false,
        revoking: false,
        paired_at: Some("2026-12-29T01:00:00Z".into()),
        last_connected_at: Some("2026-12-29T05:15:00Z".into()),
        connected: true,
        active_connections: 1,
    };
    panel.paired_peers = vec![peer.clone()];
    panel.paired_peers_loaded = true;
    panel.route(Page::RevokePeer(peer.clone()), Some("confirm"));

    let (rtx, rrx) = channel();
    panel.peers_pending = Some((rrx, true));
    rtx.send(Err(
        "credential revoked for Stuck Laptop (peer-stuck), but 1 active connection(s) did not finish disconnecting".into(),
    ))
    .unwrap();
    assert!(panel.tick());
    assert!(
        panel
            .error
            .as_deref()
            .is_some_and(|e| e.contains("did not finish disconnecting"))
    );

    let mut revoking_peer = peer;
    revoking_peer.revoking = true;
    let (ptx, prx) = channel();
    panel.peers_pending = Some((prx, false));
    ptx.send(Ok(Reply::PairedPeers(vec![revoking_peer])))
        .unwrap();
    assert!(panel.tick());
    assert!(
        panel
            .error
            .as_deref()
            .is_some_and(|e| e.contains("did not finish disconnecting"))
    );
    let screen = drawn(&panel, 120);
    assert!(screen.contains("Status: Removing"), "{screen}");
    assert!(screen.contains("Remove computer"), "{screen}");
    assert!(screen.contains("did not finish disconnecting"), "{screen}");
}
