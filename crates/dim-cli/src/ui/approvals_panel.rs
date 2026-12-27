use dim_agent_types::{PermissionPolicy, PermissionPreset};

use crate::args::permission::PRESETS;
use crate::model::session::{Area, ExecutionSnapshot, SandboxBackend};
use crate::ui::i18n::{t, tf};
use crate::ui::list_panel::{Event, Item, ListPanel};
use crate::ui::prompts::Effect;
use crate::ui::terminal::KeyEvent;
use crate::ui::theme::Palette;

const SANDBOX: &str = "sandbox";
const NETWORK: &str = "network";

#[derive(Clone, Debug)]
pub struct CommandBoundary {
    pub execution: Option<ExecutionSnapshot>,
    pub backend: Option<SandboxBackend>,
    pub auto_review_supported: bool,
    pub computer: Option<String>,
}

impl CommandBoundary {
    pub fn on(computer: Option<String>) -> Self {
        Self {
            execution: None,
            backend: None,
            auto_review_supported: true,
            computer,
        }
    }

    fn unavailable_reason(&self) -> Option<&str> {
        self.backend.as_ref()?.unavailable.as_deref()
    }

    fn write_only_reason(&self) -> Option<&str> {
        self.backend.as_ref()?.write_only.as_deref()
    }

    fn reported_strict_workspace(&self) -> Option<bool> {
        self.backend.as_ref()?.strict_workspace
    }

    fn strict_workspace(&self) -> bool {
        self.reported_strict_workspace() == Some(true)
    }

    fn confines(&self, preset: PermissionPreset) -> bool {
        match preset {
            PermissionPreset::ReadOnly => false,
            PermissionPreset::WorkspaceWrite | PermissionPreset::AutoReview => true,
            PermissionPreset::FullAccess => self.strict_workspace(),
        }
    }

    pub fn warning(&self, preset: PermissionPreset) -> Option<&'static str> {
        if !self.confines(preset) {
            return None;
        }
        let execution = self.execution.as_ref();
        if execution.is_some_and(|execution| !execution.sandbox) {
            Some(t("Sandbox off"))
        } else if self.unavailable_reason().is_some() {
            Some(t("No sandbox"))
        } else if self.write_only_reason().is_some()
            && (self.strict_workspace() || execution.is_some_and(|execution| !execution.network))
        {
            Some(t("Commands refused"))
        } else if execution.is_some_and(|execution| !execution.network) {
            Some(t("No network"))
        } else if self.write_only_reason().is_some() {
            Some(t("Write-only sandbox"))
        } else {
            None
        }
    }

    fn effect(&self, preset: PermissionPreset) -> Option<String> {
        if preset == PermissionPreset::ReadOnly {
            return None;
        }
        if !self.confines(preset) {
            return self.backend.as_ref().map(|backend| {
                t(if backend.strict_workspace.is_some() {
                    "Now: commands run without a sandbox."
                } else {
                    "Now: commands run without a sandbox, unless this server confines them to a workspace."
                })
                .into()
            });
        }
        let execution = self.execution.as_ref();
        if execution.is_some_and(|execution| !execution.sandbox) {
            return Some(
                t(if preset == PermissionPreset::FullAccess {
                    "Now: commands run without a sandbox."
                } else {
                    "Now: commands run without a sandbox; only file tools stay in the workspace."
                })
                .into(),
            );
        }
        if let Some(reason) = self.unavailable_reason() {
            return Some(tf(
                "Sandbox is unavailable on this host: {reason}",
                &[("reason", reason)],
            ));
        }
        let execution = execution?;
        if self.write_only_reason().is_some() {
            return Some(
                t(if self.strict_workspace() {
                    "Now: new commands are refused because this server requires strict isolation that this write-only sandbox does not support."
                } else if execution.network {
                    "Now: commands write only the workspace and granted paths and can use the network, but credential reads are not blocked on this host."
                } else {
                    "Now: new commands are refused because this write-only sandbox cannot disable network access."
                })
                .into(),
            );
        }
        Some(
            t(if self.strict_workspace() {
                "Now: this server keeps commands inside its workspace in every mode."
            } else if execution.network {
                "Now: commands write only the workspace and granted paths, cannot read credentials, and can use the network."
            } else {
                "Now: commands write only the workspace and granted paths, cannot read credentials, and have no network."
            })
            .into(),
        )
    }
}

fn switch_label(on: bool) -> &'static str {
    t(if on { "On" } else { "Off" })
}

pub struct ApprovalsPanel {
    list: ListPanel,
    preset: Option<PermissionPreset>,
    boundary: CommandBoundary,
    saving: bool,
    error: Option<String>,
}

impl ApprovalsPanel {
    pub fn new(policy: Option<&PermissionPolicy>, boundary: CommandBoundary) -> Self {
        let mut panel = Self {
            list: ListPanel::new("Permissions", "", "", "", "", false)
                .without_filter()
                .with_inline_rows()
                .with_section_headings(),
            preset: policy.map(|policy| policy.preset),
            boundary,
            saving: false,
            error: None,
        };
        let focus = panel.preset.map(preset_name);
        panel.refresh(focus);
        panel
    }

    pub fn focus_sandbox(mut self) -> Self {
        self.refresh(Some(SANDBOX));
        self
    }

    pub fn set_policy(&mut self, policy: Option<&PermissionPolicy>) {
        self.preset = policy.map(|policy| policy.preset);
        self.keep_focus();
    }

    pub fn set_boundary(&mut self, boundary: CommandBoundary) {
        self.boundary = boundary;
        self.keep_focus();
    }

    pub fn settle_save(&mut self, error: Option<String>) {
        self.saving = false;
        self.error = error.or(self.error.take());
        self.keep_focus();
    }

    fn keep_focus(&mut self) {
        let selected = self.list.selected_id();
        self.refresh(selected.as_deref());
    }

    fn supports(&self, preset: PermissionPreset) -> bool {
        preset != PermissionPreset::AutoReview || self.boundary.auto_review_supported
    }

    fn unused(&self) -> bool {
        self.preset == Some(PermissionPreset::FullAccess)
            && self.boundary.reported_strict_workspace() == Some(false)
    }

    fn switches(&self) -> Option<&ExecutionSnapshot> {
        self.boundary.execution.as_ref().filter(|_| !self.unused())
    }

    fn switch_detail(&self, id: &str) -> &'static str {
        if self.unused() {
            return t("Not used in Full access");
        }
        match self.switches() {
            None => t("Not available"),
            Some(execution) if id == SANDBOX => {
                if execution.sandbox && self.boundary.write_only_reason().is_some() {
                    t("On (write-only)")
                } else {
                    switch_label(execution.sandbox)
                }
            }
            Some(execution) if !execution.sandbox => t("Not used while the sandbox is off"),
            Some(execution) => {
                if self.boundary.write_only_reason().is_some() {
                    if execution.network {
                        t("On (cannot turn off)")
                    } else {
                        t("Off (refuses commands)")
                    }
                } else {
                    switch_label(execution.network)
                }
            }
        }
    }

    fn toggled(&self, id: &str) -> Option<Effect> {
        let execution = self.switches().filter(|_| !self.saving)?;
        let (sandbox, network) = match id {
            SANDBOX => (!execution.sandbox, execution.network),
            _ if execution.sandbox => {
                if self.boundary.write_only_reason().is_some() && execution.network {
                    return None;
                }
                (true, !execution.network)
            }
            _ => return None,
        };
        Some(Effect::SaveIsolation {
            expected_revision: execution.revision.clone(),
            sandbox,
            network,
        })
    }

    fn refresh(&mut self, focus: Option<&str>) {
        let current = self.preset;
        let scope = self.boundary.computer.as_ref().map_or_else(
            || t("Command sandbox · all sessions on this computer").to_owned(),
            |computer| {
                tf(
                    "Command sandbox · all sessions on {computer}",
                    &[("computer", computer)],
                )
            },
        );
        let items = std::iter::once(Item::heading(t("Permission mode")))
            .chain(PRESETS.into_iter().map(|preset| {
                let marker = if Some(preset) == current {
                    "(*)"
                } else {
                    "( )"
                };
                Item::new(
                    preset_name(preset),
                    format!("{marker} {}", preset_label(preset)),
                    if self.supports(preset) {
                        ""
                    } else {
                        t("Not available")
                    },
                )
            }))
            .chain([
                Item::heading(scope),
                Item::new(SANDBOX, t("Sandbox"), self.switch_detail(SANDBOX)),
                Item::new(NETWORK, t("Network access"), self.switch_detail(NETWORK)),
                Item::heading(t("Related settings")),
                Item::new("rules", t("Command rules"), "›"),
                Item::new("grants", t("Workspace grants"), "›"),
                Item::new("auto-review-model", t("Auto-review model"), "›"),
            ])
            .collect::<Vec<_>>();
        self.list
            .set_items(Ok(items), Some(focus.unwrap_or(preset_name(PRESETS[0]))));
        self.focus_hint();
    }

    fn focus_hint(&mut self) {
        let selected = self.list.selected_id();
        let (action, note) = match selected.as_deref() {
            Some("rules") => (
                t("open"),
                t("User-wide command rules. Allow skips asks, never denials.").to_owned(),
            ),
            Some("grants") => (
                t("open"),
                t("Saved path grants for this workspace. Remove entries to revoke access.")
                    .to_owned(),
            ),
            Some("auto-review-model") => (
                t("open"),
                t("Choose the model used for Auto review.").to_owned(),
            ),
            Some(SANDBOX) => (
                t("switch"),
                t(if self.boundary.strict_workspace() {
                    "Confines commands in every mode on this server. Applies to new commands."
                } else if self.boundary.write_only_reason().is_some() {
                    "Write-only confinement in Workspace write and Auto review (credential reads are not blocked). Applies to new commands."
                } else {
                    "Confines commands in Workspace write and Auto review. Applies to new commands."
                })
                .to_owned(),
            ),
            Some(NETWORK) => {
                if self.boundary.write_only_reason().is_some() {
                    if self
                        .boundary
                        .execution
                        .as_ref()
                        .is_some_and(|execution| !execution.network)
                    {
                        (
                            t("switch"),
                            t("This write-only sandbox cannot disable network access; turning it off refuses commands. Turn it on to run commands.")
                                .to_owned(),
                        )
                    } else {
                        (
                            t("keep on"),
                            t("This write-only sandbox cannot disable network access; disabling it would refuse commands.")
                                .to_owned(),
                        )
                    }
                } else {
                    (
                        t("switch"),
                        t("Network access for sandboxed commands. Applies to new commands.")
                            .to_owned(),
                    )
                }
            }
            name => {
                let preset = PRESETS
                    .into_iter()
                    .find(|preset| Some(preset_name(*preset)) == name)
                    .expect("permission rows name a preset");
                (
                    if Some(preset) == self.preset {
                        t("keep mode")
                    } else {
                        t("use mode")
                    },
                    if self.supports(preset) {
                        tf(
                            "Current session; remembered for new sessions. {consequence}",
                            &[("consequence", consequence(preset))],
                        )
                    } else {
                        t("The connected server is too old for Auto review. Update Dim there to use it.")
                            .to_owned()
                    },
                )
            }
        };
        self.list.set_hint(tf(
            "↑↓/Tab move · Enter {action} · Esc close",
            &[("action", action)],
        ));
        self.list.set_notes(
            self.error
                .clone()
                .into_iter()
                .chain([note])
                .chain(self.preset.and_then(|preset| self.boundary.effect(preset)))
                .collect(),
        );
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        let event = self.list.handle_key(key);
        self.focus_hint();
        match event {
            Event::Close => Effect::Close,
            Event::Pick { id, .. } => match id.as_str() {
                "rules" => Effect::OpenArea {
                    area: Area::Permissions,
                    note: None,
                },
                "grants" => Effect::OpenArea {
                    area: Area::WorkspaceGrants,
                    note: None,
                },
                "auto-review-model" => {
                    Effect::Setting(crate::ui::settings_panel::Setting::AutoReview)
                }
                SANDBOX | NETWORK => match self.toggled(&id) {
                    Some(effect) => {
                        self.saving = true;
                        self.error = None;
                        self.focus_hint();
                        effect
                    }
                    None => Effect::None,
                },
                name => match PRESETS
                    .into_iter()
                    .find(|preset| preset_name(*preset) == name && self.supports(*preset))
                {
                    Some(preset) => Effect::SetPermission(preset),
                    None => Effect::None,
                },
            },
            Event::None | Event::Refresh => Effect::None,
        }
    }

    pub fn render(&self, width: usize, rows: usize, palette: &Palette) -> Vec<String> {
        self.list.render(width, rows, palette)
    }
}

fn preset_name(preset: PermissionPreset) -> &'static str {
    crate::args::permission::name(preset)
}

pub(crate) fn preset_label(preset: PermissionPreset) -> &'static str {
    t(match preset {
        PermissionPreset::ReadOnly => "Read only",
        PermissionPreset::WorkspaceWrite => "Workspace write",
        PermissionPreset::AutoReview => "Auto review",
        PermissionPreset::FullAccess => "Full access",
    })
}

fn consequence(preset: PermissionPreset) -> &'static str {
    t(match preset {
        PermissionPreset::ReadOnly => "Writes and commands denied; external reads may ask.",
        PermissionPreset::WorkspaceWrite => {
            "Workspace and granted paths writable; other risks usually ask."
        }
        PermissionPreset::AutoReview => {
            "Safe asks are auto-reviewed; risky actions escalate to you with a summary."
        }
        PermissionPreset::FullAccess => {
            "Files and commands run without prompts. Explicit denies remain."
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::render::panel::strip_escapes;
    use crate::ui::theme::palette::terminal_palette;
    use crate::ui::theme::{Appearance, ColorMode};

    #[test]
    fn the_panel_draws_its_title_and_rows_in_the_interface_language() {
        let previous = crate::ui::i18n::active();
        crate::ui::i18n::set(crate::ui::i18n::Locale::ZhCn);
        let panel = ApprovalsPanel::new(
            Some(&PermissionPolicy::default()),
            CommandBoundary::on(None),
        );
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        let drawn = panel
            .render(80, 24, &palette)
            .iter()
            .map(|row| strip_escapes(row))
            .collect::<Vec<_>>()
            .join("\n");
        crate::ui::i18n::set(previous);
        for english in ["Permissions", "Related settings"] {
            let translated = crate::ui::i18n::t_in(crate::ui::i18n::Locale::ZhCn, english);
            assert_ne!(translated, english, "{english} has no translation");
            assert!(drawn.contains(translated), "{english} drew as {drawn}");
        }
    }

    #[test]
    fn write_only_backend_reports_read_limit_and_refuses_offline_mode() {
        use crate::ui::terminal::{KeyCode, Modifiers};

        let backend: SandboxBackend = serde_json::from_value(serde_json::json!({
            "available": true,
            "writeOnly": true,
            "strictWorkspace": false,
            "reason": "legacy Windows write-only sandbox"
        }))
        .unwrap();
        assert_eq!(
            backend.write_only.as_deref(),
            Some("legacy Windows write-only sandbox")
        );
        assert!(backend.unavailable.is_none());

        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        let render = |panel: &ApprovalsPanel| {
            panel
                .render(160, 30, &palette)
                .iter()
                .map(|row| strip_escapes(row))
                .collect::<Vec<_>>()
                .join("\n")
        };

        let mut online_boundary = CommandBoundary::on(None);
        online_boundary.backend = Some(backend.clone());
        online_boundary.execution = Some(ExecutionSnapshot {
            revision: "r1".into(),
            sandbox: true,
            network: true,
        });
        assert_eq!(
            online_boundary.warning(PermissionPreset::WorkspaceWrite),
            Some("Write-only sandbox")
        );
        let workspace_policy = PermissionPolicy {
            preset: PermissionPreset::WorkspaceWrite,
            ..PermissionPolicy::default()
        };
        let mut online_panel =
            ApprovalsPanel::new(Some(&workspace_policy), online_boundary).focus_sandbox();
        let online_text = render(&online_panel);
        assert!(online_text.contains("On (write-only)"), "{online_text}");
        assert!(
            online_text.contains("On (cannot turn off)"),
            "{online_text}"
        );
        assert!(
            online_text.contains("credential reads are not blocked on this host"),
            "{online_text}"
        );
        assert!(
            !online_text.contains("cannot read credentials"),
            "{online_text}"
        );

        let _ = online_panel.handle_key(KeyEvent::new(KeyCode::Down, Modifiers::NONE));
        let disable_attempt =
            online_panel.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE));
        assert!(
            matches!(disable_attempt, Effect::None),
            "write-only panel must not offer turning network off"
        );

        let mut saved_offline_boundary = CommandBoundary::on(None);
        saved_offline_boundary.backend = Some(backend);
        saved_offline_boundary.execution = Some(ExecutionSnapshot {
            revision: "r2".into(),
            sandbox: true,
            network: false,
        });
        assert_eq!(
            saved_offline_boundary.warning(PermissionPreset::WorkspaceWrite),
            Some("Commands refused")
        );
        let mut offline_panel =
            ApprovalsPanel::new(Some(&workspace_policy), saved_offline_boundary).focus_sandbox();
        let offline_text = render(&offline_panel);
        assert!(
            offline_text.contains("Off (refuses commands)"),
            "{offline_text}"
        );
        assert!(
            offline_text.contains(
                "new commands are refused because this write-only sandbox cannot disable network access"
            ),
            "{offline_text}"
        );
        assert!(!offline_text.contains("have no network"), "{offline_text}");

        let _ = offline_panel.handle_key(KeyEvent::new(KeyCode::Down, Modifiers::NONE));
        let recover = offline_panel.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE));
        assert!(matches!(
            recover,
            Effect::SaveIsolation {
                sandbox: true,
                network: true,
                ..
            }
        ));
    }
}
