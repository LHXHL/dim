use crate::model::session::{HostEnvironmentItem, SessionEnvs};
use crate::ui::i18n::t;
use crate::ui::list_panel::{Event, Item, ListPanel};
use crate::ui::prompts::Effect;
use crate::ui::terminal::{KeyCode, KeyEvent, Modifiers};
use crate::ui::theme::Palette;

const NEW_E2B_ID: &str = "action:new-e2b";
const SESSION_PREFIX: &str = "session:";
const ATTACH_PREFIX: &str = "attach:";
const HINT: &str = "Enter default/attach · Ctrl+X detach · Ctrl+R refresh · Esc close";

pub struct EnvPanel {
    list: ListPanel,
    has_session: bool,
    session_count: usize,
    available: Option<Result<Vec<HostEnvironmentItem>, String>>,
}

impl EnvPanel {
    pub fn new(has_session: bool, current: Option<&SessionEnvs>) -> Self {
        let list = ListPanel::new(
            "Environments",
            t(HINT),
            "Loading environments…",
            "No environments available",
            "No matching environments",
            true,
        )
        .with_section_headings();
        let mut panel = Self {
            list,
            has_session,
            session_count: current.map_or(0, |s| s.envs.len()),
            available: None,
        };
        if let Some(session) = current {
            panel.rebuild(Some(session), Ok(&[]));
        }
        panel
    }

    pub fn update(
        &mut self,
        session: Option<&SessionEnvs>,
        available: Result<&[HostEnvironmentItem], String>,
    ) {
        self.available = Some(match &available {
            Ok(hosts) => Ok(hosts.to_vec()),
            Err(error) => Err(error.clone()),
        });
        self.rebuild(session, available);
    }

    pub fn update_session(&mut self, session: Option<&SessionEnvs>) {
        let available = self.available.clone();
        match available {
            Some(Ok(hosts)) => self.rebuild(session, Ok(&hosts)),
            Some(Err(error)) => self.rebuild(session, Err(error)),
            None => self.rebuild(session, Ok(&[])),
        }
    }

    fn rebuild(
        &mut self,
        session: Option<&SessionEnvs>,
        available: Result<&[HostEnvironmentItem], String>,
    ) {
        self.session_count = session.map_or(0, |s| s.envs.len());
        let mut items = Vec::new();
        let mut attached_targets = std::collections::BTreeSet::new();

        if let Some(session) = session {
            items.push(Item::heading(t("Session environments")));
            for entry in &session.envs {
                attached_targets.insert(entry.target.clone());
                let is_default = entry.target == session.default_env;
                let dot = if entry.online { "●" } else { "○" };
                let mark = if is_default { "★ " } else { "  " };
                let label = format!("{mark}{dot} {}", entry.target);
                let mut parts = Vec::new();
                if let Some(os) = &entry.os {
                    if let Some(arch) = &entry.arch {
                        parts.push(format!("{os}/{arch}"));
                    } else {
                        parts.push(os.clone());
                    }
                }
                if !entry.online {
                    parts.push("offline".to_owned());
                }
                parts.push(entry.cwd.clone());
                let mut item = Item::new(
                    format!("{SESSION_PREFIX}{}", entry.target),
                    label,
                    parts.join(" · "),
                );
                item.active = is_default;
                items.push(item);
            }
        }

        match available {
            Ok(hosts) => {
                let unattached: Vec<&HostEnvironmentItem> = hosts
                    .iter()
                    .filter(|host| !attached_targets.contains(&host.target))
                    .collect();
                if !unattached.is_empty() || self.has_session {
                    items.push(Item::heading(t("Available environments")));
                }
                for host in unattached {
                    let dot = if host.online { "●" } else { "○" };
                    let label = format!("+ {dot} {}", host.target);
                    let mut parts = Vec::new();
                    if let Some(os) = &host.os {
                        if let Some(arch) = &host.arch {
                            parts.push(format!("{os}/{arch}"));
                        } else {
                            parts.push(os.clone());
                        }
                    }
                    if let Some(home) = &host.home {
                        parts.push(home.clone());
                    }
                    items.push(Item::new(
                        format!("{ATTACH_PREFIX}{}", host.target),
                        label,
                        parts.join(" · "),
                    ));
                }
                if self.has_session {
                    items.push(Item::new(
                        NEW_E2B_ID,
                        format!("+ {}", t("New E2B sandbox")),
                        "E2B",
                    ));
                }
                let selected = session.map(|s| format!("{SESSION_PREFIX}{}", s.default_env));
                self.list.set_items(Ok(items), selected.as_deref());
            }
            Err(error) => {
                if items.is_empty() {
                    self.list.set_items(Err(error), None);
                } else {
                    if self.has_session {
                        items.push(Item::heading(t("Available environments")));
                        items.push(Item::new(
                            NEW_E2B_ID,
                            format!("+ {}", t("New E2B sandbox")),
                            "E2B",
                        ));
                    }
                    let selected = session.map(|s| format!("{SESSION_PREFIX}{}", s.default_env));
                    self.list.set_items(Ok(items), selected.as_deref());
                }
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.list.paste(text);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        if matches!(key.code, KeyCode::Char('x') | KeyCode::Char('X'))
            && key.mods.contains(Modifiers::CTRL)
            && self.has_session
            && self.session_count > 1
            && let Some(id) = self.list.selected_id()
            && let Some(target) = id.strip_prefix(SESSION_PREFIX)
        {
            return Effect::EnvDetach(target.to_owned());
        }
        match self.list.handle_key(key) {
            Event::Close => Effect::Close,
            Event::Refresh => {
                self.list.loading();
                Effect::EnvRefresh
            }
            Event::Pick { id, .. } => {
                if id == NEW_E2B_ID {
                    Effect::EnvConnectE2b
                } else if let Some(target) = id.strip_prefix(SESSION_PREFIX) {
                    Effect::EnvSetDefault(target.to_owned())
                } else if let Some(target) = id.strip_prefix(ATTACH_PREFIX) {
                    Effect::EnvAttach(target.to_owned())
                } else {
                    Effect::None
                }
            }
            Event::None => Effect::None,
        }
    }

    pub fn cursor(&self, width: usize) -> Option<(usize, usize)> {
        self.list.cursor(width)
    }

    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        self.list.render(width, rows, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::session::SessionEnvEntry;

    fn key(code: KeyCode, mods: Modifiers) -> KeyEvent {
        KeyEvent { code, mods }
    }

    #[test]
    fn env_panel_routes_set_default_attach_detach_and_new_e2b() {
        let session = SessionEnvs {
            default_env: "local".into(),
            envs: vec![
                SessionEnvEntry {
                    target: "local".into(),
                    cwd: "/repo".into(),
                    online: true,
                    os: Some("macos".into()),
                    arch: Some("aarch64".into()),
                },
                SessionEnvEntry {
                    target: "gpu-box".into(),
                    cwd: "/work".into(),
                    online: true,
                    os: Some("linux".into()),
                    arch: Some("x86_64".into()),
                },
            ],
        };
        let available = vec![HostEnvironmentItem {
            target: "staging".into(),
            online: true,
            os: Some("linux".into()),
            arch: Some("x86_64".into()),
            home: Some("/home/staging".into()),
        }];

        let mut panel = EnvPanel::new(true, Some(&session));
        panel.update(Some(&session), Ok(&available));

        assert_eq!(
            panel.handle_key(key(KeyCode::Enter, Modifiers::NONE)),
            Effect::EnvSetDefault("local".into())
        );
        panel.handle_key(key(KeyCode::Down, Modifiers::NONE));
        assert_eq!(
            panel.handle_key(key(KeyCode::Char('x'), Modifiers::CTRL)),
            Effect::EnvDetach("gpu-box".into())
        );
        panel.handle_key(key(KeyCode::Down, Modifiers::NONE));
        assert_eq!(
            panel.handle_key(key(KeyCode::Enter, Modifiers::NONE)),
            Effect::EnvAttach("staging".into())
        );
        panel.handle_key(key(KeyCode::Down, Modifiers::NONE));
        assert_eq!(
            panel.handle_key(key(KeyCode::Enter, Modifiers::NONE)),
            Effect::EnvConnectE2b
        );
    }
}
