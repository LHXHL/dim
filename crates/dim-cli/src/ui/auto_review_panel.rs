use dim_agent_types::ModelId;

use crate::model::session::{AutoReviewModelOption, AutoReviewSnapshot};
use crate::ui::i18n::t;
use crate::ui::list_panel::{Event, Item, ListPanel};
use crate::ui::prompts::Effect;
use crate::ui::terminal::{KeyCode, KeyEvent};
use crate::ui::theme::Palette;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Overview,
    PickModel,
    PickDecisionModel,
}

pub struct AutoReviewPanel {
    list: ListPanel,
    mode: Mode,
    snapshot: Option<AutoReviewSnapshot>,
    busy: bool,
    message: Option<String>,
}

impl AutoReviewPanel {
    pub fn new() -> Self {
        Self {
            list: Self::overview_list(),
            mode: Mode::Overview,
            snapshot: None,
            busy: true,
            message: None,
        }
    }

    fn overview_list() -> ListPanel {
        ListPanel::new(
            t("Auto-review model"),
            t("↑↓ move · Enter select · Esc close"),
            t("Loading auto-review settings…"),
            "",
            "",
            false,
        )
        .without_filter()
    }

    fn picker_list(title: &'static str) -> ListPanel {
        ListPanel::new(
            title,
            t("↑↓ move · Enter select · Esc close"),
            "",
            "",
            "",
            false,
        )
    }

    pub fn set_snapshot(&mut self, result: Result<AutoReviewSnapshot, String>) {
        self.busy = false;
        self.mode = Mode::Overview;
        match result {
            Ok(snapshot) => {
                self.snapshot = Some(snapshot);
                self.message = None;
            }
            Err(error) => {
                self.message = Some(error);
            }
        }
        self.refresh();
    }

    fn model_label(
        selected: Option<&ModelId>,
        options: &[AutoReviewModelOption],
        default_label: &str,
    ) -> String {
        let Some(model) = selected else {
            return default_label.to_owned();
        };
        if let Some(option) = options.iter().find(|item| &item.id == model) {
            format!("{} ({})", option.label, option.provider_name)
        } else {
            format!("{}/{}", model.provider_id, model.model_id)
        }
    }

    fn encode_model_id(id: &ModelId) -> String {
        format!("model:{}\0{}", id.provider_id, id.model_id)
    }

    fn decode_model_id(raw: &str) -> Option<ModelId> {
        let rest = raw.strip_prefix("model:")?;
        let (provider_id, model_id) = rest.split_once('\0')?;
        Some(ModelId {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        })
    }

    fn refresh(&mut self) {
        match self.mode {
            Mode::Overview => self.refresh_overview(),
            Mode::PickModel => self.refresh_picker(false),
            Mode::PickDecisionModel => self.refresh_picker(true),
        }
    }

    fn refresh_overview(&mut self) {
        let mut items = Vec::new();
        let mut notes = Vec::new();
        if let Some(message) = &self.message {
            items.push(Item::heading(message));
        }
        if let Some(snapshot) = &self.snapshot {
            notes.push(
                t("Auto-review model falls back to manual approval on error or timeout.").into(),
            );
            let model_text = Self::model_label(
                snapshot.model.as_ref(),
                &snapshot.models,
                t("Follow session model"),
            );
            items.push(Item::new(
                "model",
                t("Auto-review model"),
                format!("{model_text} ›"),
            ));
            if !snapshot.decision_models.is_empty() || snapshot.decision_model.is_some() {
                notes.push(t("Optional decision model for faster approval checks.").into());
                let fast_text = Self::model_label(
                    snapshot.decision_model.as_ref(),
                    &snapshot.decision_models,
                    t("Off"),
                );
                items.push(Item::new(
                    "decision-model",
                    t("Fast approval"),
                    format!("{fast_text} ›"),
                ));
            }
            if snapshot.model.is_some() || snapshot.decision_model.is_some() {
                items.push(Item::new("reset", t("Reset to defaults"), ""));
            }
        }
        items.push(Item::new(
            "reload",
            t("Reload"),
            t("Discard edits and read the current settings"),
        ));
        let selected = self.list.selected_id();
        self.list = Self::overview_list().with_notes(notes);
        self.list.set_items(Ok(items), selected.as_deref());
    }

    fn refresh_picker(&mut self, decision: bool) {
        let Some(snapshot) = &self.snapshot else {
            self.mode = Mode::Overview;
            self.refresh_overview();
            return;
        };
        let (title, clear_label, current, options) = if decision {
            (
                t("Fast approval"),
                t("Off"),
                snapshot.decision_model.as_ref(),
                snapshot.decision_models.as_slice(),
            )
        } else {
            (
                t("Auto-review model"),
                t("Follow session model"),
                snapshot.model.as_ref(),
                snapshot.models.as_slice(),
            )
        };
        let mut items = vec![Item::new(
            "clear",
            clear_label,
            if current.is_none() { t("selected") } else { "" },
        )];
        for option in options {
            let detail = if current == Some(&option.id) {
                format!("{} · {}", option.provider_name, t("selected"))
            } else {
                option.provider_name.clone()
            };
            items.push(Item::new(
                Self::encode_model_id(&option.id),
                &option.label,
                detail,
            ));
        }
        let focus = current
            .map(Self::encode_model_id)
            .unwrap_or_else(|| "clear".to_owned());
        self.list = Self::picker_list(title);
        self.list.set_items(Ok(items), Some(&focus));
    }

    pub fn paste(&mut self, text: &str) {
        self.list.paste(text);
    }

    pub fn cursor(&self, width: usize) -> Option<(usize, usize)> {
        if self.mode == Mode::Overview {
            None
        } else {
            self.list.cursor(width)
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        if self.busy {
            return if key.code == KeyCode::Esc && self.snapshot.is_none() {
                Effect::Close
            } else {
                Effect::None
            };
        }
        match self.list.handle_key(key) {
            Event::Close => {
                if self.mode != Mode::Overview {
                    self.mode = Mode::Overview;
                    self.refresh();
                    Effect::None
                } else {
                    Effect::Close
                }
            }
            Event::Pick { id, .. } => match self.mode {
                Mode::Overview => match id.as_str() {
                    "model" => {
                        self.mode = Mode::PickModel;
                        self.refresh();
                        Effect::None
                    }
                    "decision-model" => {
                        self.mode = Mode::PickDecisionModel;
                        self.refresh();
                        Effect::None
                    }
                    "reset" => {
                        let Some(snapshot) = &self.snapshot else {
                            return Effect::None;
                        };
                        self.busy = true;
                        Effect::SaveAutoReview {
                            expected_revision: snapshot.revision.clone(),
                            model: None,
                            decision_model: None,
                        }
                    }
                    "reload" => {
                        self.busy = true;
                        Effect::ReadAutoReview
                    }
                    _ => Effect::None,
                },
                Mode::PickModel => {
                    let Some(snapshot) = &self.snapshot else {
                        return Effect::None;
                    };
                    let next_model = if id == "clear" {
                        None
                    } else {
                        Self::decode_model_id(&id)
                    };
                    self.busy = true;
                    Effect::SaveAutoReview {
                        expected_revision: snapshot.revision.clone(),
                        model: next_model,
                        decision_model: snapshot.decision_model.clone(),
                    }
                }
                Mode::PickDecisionModel => {
                    let Some(snapshot) = &self.snapshot else {
                        return Effect::None;
                    };
                    let next_decision = if id == "clear" {
                        None
                    } else {
                        Self::decode_model_id(&id)
                    };
                    self.busy = true;
                    Effect::SaveAutoReview {
                        expected_revision: snapshot.revision.clone(),
                        model: snapshot.model.clone(),
                        decision_model: next_decision,
                    }
                }
            },
            Event::None | Event::Refresh => Effect::None,
        }
    }

    pub fn render(&self, width: usize, rows: usize, palette: &Palette) -> Vec<String> {
        self.list.render(width, rows, palette)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::render::panel::strip_escapes;
    use crate::ui::terminal::Modifiers;
    use crate::ui::theme::palette::terminal_palette;
    use crate::ui::theme::{Appearance, ColorMode};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            mods: Modifiers(0),
        }
    }

    #[test]
    fn fast_approval_row_appears_only_when_decision_models_exist() {
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        let mut without = AutoReviewPanel::new();
        without.set_snapshot(Ok(AutoReviewSnapshot {
            revision: "r1".into(),
            model: None,
            decision_model: None,
            models: vec![AutoReviewModelOption {
                id: ModelId {
                    provider_id: "openai".into(),
                    model_id: "gpt-4o-mini".into(),
                },
                label: "GPT-4o mini".into(),
                provider_name: "OpenAI".into(),
            }],
            decision_models: Vec::new(),
        }));
        let rendered_without = without
            .render(80, 24, &palette)
            .iter()
            .map(|row| strip_escapes(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_without.contains("Auto-review model"));
        assert!(!rendered_without.contains("Fast approval"));

        let mut with_fast = AutoReviewPanel::new();
        with_fast.set_snapshot(Ok(AutoReviewSnapshot {
            revision: "r2".into(),
            model: None,
            decision_model: None,
            models: vec![],
            decision_models: vec![AutoReviewModelOption {
                id: ModelId {
                    provider_id: "jev".into(),
                    model_id: "jev-fast".into(),
                },
                label: "Jev Fast".into(),
                provider_name: "Jev".into(),
            }],
        }));
        let rendered_with = with_fast
            .render(80, 24, &palette)
            .iter()
            .map(|row| strip_escapes(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_with.contains("Fast approval"));

        assert_eq!(with_fast.handle_key(key(KeyCode::Down)), Effect::None);
        assert_eq!(with_fast.handle_key(key(KeyCode::Enter)), Effect::None);
        assert_eq!(with_fast.handle_key(key(KeyCode::Down)), Effect::None);
        assert_eq!(
            with_fast.handle_key(key(KeyCode::Enter)),
            Effect::SaveAutoReview {
                expected_revision: "r2".into(),
                model: None,
                decision_model: Some(ModelId {
                    provider_id: "jev".into(),
                    model_id: "jev-fast".into(),
                }),
            }
        );
    }
}
