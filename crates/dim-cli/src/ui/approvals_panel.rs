use dim_agent_types::{PermissionPolicy, PermissionPreset};

use crate::model::session::Area;
use crate::permission::PRESETS;
use crate::ui::i18n::{t, tf};
use crate::ui::list_panel::{Event, Item, ListPanel};
use crate::ui::prompts::Effect;
use crate::ui::terminal::KeyEvent;
use crate::ui::theme::Palette;

pub struct ApprovalsPanel {
    list: ListPanel,
    preset: Option<PermissionPreset>,
}

impl ApprovalsPanel {
    pub fn new(policy: Option<&PermissionPolicy>) -> Self {
        let mut panel = Self {
            list: ListPanel::new("Permissions", "", "", "", "", false)
                .without_filter()
                .with_inline_rows()
                .with_section_headings(),
            preset: policy.map(|policy| policy.preset),
        };
        panel.refresh();
        panel
    }

    pub fn set_policy(&mut self, policy: Option<&PermissionPolicy>) {
        self.preset = policy.map(|policy| policy.preset);
        self.refresh();
    }

    fn refresh(&mut self) {
        let current = self.preset;
        let selected = self.list.selected_id();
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
                    "",
                )
            }))
            .chain([
                Item::heading(t("Related settings")),
                Item::new("rules", t("Command rules"), "›"),
                Item::new("grants", t("Workspace grants"), "›"),
                Item::new("auto-review-model", t("Auto-review model"), "›"),
                Item::new("isolation", t("Process isolation"), "›"),
            ])
            .collect::<Vec<_>>();
        let focus = selected
            .as_deref()
            .or(current.map(preset_name))
            .unwrap_or_else(|| preset_name(PRESETS[0]));
        self.list.set_items(Ok(items), Some(focus));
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
            Some("isolation") => (
                t("open"),
                t("Opens Settings; host sandbox options for bounded modes; does not restrict Full access.")
                    .to_owned(),
            ),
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
                    tf(
                        "Current session; remembered for new sessions. {consequence}",
                        &[("consequence", consequence(preset))],
                    ),
                )
            }
        };
        self.list.set_hint(tf(
            "↑↓/Tab move · Enter {action} · Esc close",
            &[("action", action)],
        ));
        self.list.set_notes(vec![note]);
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
                "isolation" => Effect::Setting(crate::ui::settings_panel::Setting::Isolation),
                name => match PRESETS
                    .into_iter()
                    .find(|preset| preset_name(*preset) == name)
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
    crate::permission::name(preset)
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
            "Workspace and granted paths writable (enforced for files and commands); other risks usually ask."
        }
        PermissionPreset::AutoReview => {
            "Safe asks are auto-reviewed; risky actions escalate to you with a summary."
        }
        PermissionPreset::FullAccess => {
            "Unrestricted files and commands without prompts (no local sandbox). Explicit denies remain."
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
        let panel = ApprovalsPanel::new(Some(&PermissionPolicy::default()));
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
}
