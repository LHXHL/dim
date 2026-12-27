use crate::model::session::{PromptField, PromptSetting, SubmitMode};
use crate::ui::i18n::{t, tf};
use crate::ui::line_input::LineInput;
use crate::ui::list_panel::{Event, Item, ListPanel};
use crate::ui::prompts::Effect;
use crate::ui::terminal::{KeyCode, KeyEvent};
use crate::ui::theme::Palette;
use crate::ui::transcript::tool_group::Detail;
use dim_agent_types::compaction_settings::CompactionWindowSpec;

pub struct Values {
    pub theme: String,
    pub language: String,
    pub fullscreen_default: bool,
    pub default_send_mode: SubmitMode,
    pub tool_detail: Detail,
    pub thinking_expanded: bool,
    pub mouse: bool,
    pub notify: bool,
    pub acp_sessions: bool,
    pub prompt_suggestion_supported: bool,
    pub compaction: Option<CompactionRow>,
    pub prompt_suggestion: Option<bool>,
    pub prompts: [Option<bool>; 3],
    pub permission: String,
    pub tool_mode: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompactionRow {
    pub effective: CompactionWindowSpec,
    pub entry: Option<CompactionWindowSpec>,
    pub capacity: Option<u64>,
    pub startup_window: Option<u64>,
    pub startup_window_explicit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Window {
    Auto,
    Tokens(u64),
}

impl Window {
    fn text(&self) -> String {
        match self {
            Window::Auto => "auto".to_owned(),
            Window::Tokens(tokens) => tokens.to_string(),
        }
    }
}

impl CompactionRow {
    fn shaped_saved(&self) -> (Option<Window>, Option<&'static str>) {
        use dim_agent_types::compaction_settings::ShapedWindow;
        let Some(capacity) = self.capacity else {
            return (None, None);
        };
        match dim_agent_types::compaction_settings::shape_compaction_window(
            self.effective,
            capacity,
        ) {
            ShapedWindow::ModelDerived => match self.effective {
                CompactionWindowSpec::Tokens(_) => (Some(Window::Auto), Some("over capacity")),
                _ => (Some(Window::Auto), None),
            },
            ShapedWindow::Shaped {
                tokens,
                raised_from,
            } => (
                Some(Window::Tokens(tokens)),
                raised_from.map(|_| "raised to the floor"),
            ),
        }
    }

    fn literal_window(&self) -> Option<Window> {
        match self.effective {
            CompactionWindowSpec::Auto => Some(Window::Auto),
            CompactionWindowSpec::Tokens(tokens) => Some(Window::Tokens(tokens)),
            CompactionWindowSpec::Percent(_) => None,
        }
    }

    pub fn detail(&self) -> String {
        let literal = self.effective.display();
        let (shaped, shape_reason) = self.shaped_saved();
        let startup = if self.startup_window_explicit {
            Some(Window::Auto)
        } else {
            self.startup_window.map(Window::Tokens)
        };
        let Some(window) = startup.or(shaped).or_else(|| self.literal_window()) else {
            return literal;
        };
        let effective = window.text();
        match startup {
            None => match shape_reason {
                None => effective,
                Some(reason) => tf(
                    "{effective} · saved {literal} ({reason})",
                    &[
                        ("effective", &effective),
                        ("literal", &literal),
                        ("reason", t(reason)),
                    ],
                ),
            },
            Some(_) => {
                let saved = shaped.or_else(|| self.literal_window());
                if saved == Some(window) {
                    return effective;
                }
                tf(
                    "{effective} · saved {literal} ({reason})",
                    &[
                        ("effective", &effective),
                        ("literal", &literal),
                        ("reason", t("set at startup")),
                    ],
                )
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Theme,
    Language,
    StartupForm,
    DefaultSendMode,
    ToolDetails,
    ThinkingDetails,
    Mouse,
    Notify,
    AcpSessions,
    PromptSuggestion,
    Compaction,
    BasePrompt,
    SummaryPrompt,
    SkillsPrompt,
    Permission,
    AutoReview,
    Isolation,
    ToolMode,
    RemoteAccess,
}

const ROWS: [(Setting, &str); 19] = [
    (Setting::Theme, "theme"),
    (Setting::Language, "language"),
    (Setting::StartupForm, "startup-form"),
    (Setting::DefaultSendMode, "default-send-mode"),
    (Setting::ToolDetails, "tool-details"),
    (Setting::ThinkingDetails, "thinking-details"),
    (Setting::Mouse, "mouse"),
    (Setting::Notify, "notify"),
    (Setting::AcpSessions, "acp-sessions"),
    (Setting::PromptSuggestion, "prompt-suggestion"),
    (Setting::Compaction, "compaction"),
    (Setting::BasePrompt, "base-prompt"),
    (Setting::SummaryPrompt, "summary-prompt"),
    (Setting::SkillsPrompt, "skills-prompt"),
    (Setting::Permission, "permission"),
    (Setting::AutoReview, "auto-review"),
    (Setting::Isolation, "isolation"),
    (Setting::ToolMode, "tool-mode"),
    (Setting::RemoteAccess, "remote-access"),
];

impl Setting {
    pub fn id(self) -> &'static str {
        ROWS.iter()
            .find(|(s, _)| *s == self)
            .map_or("", |(_, id)| id)
    }

    fn of(id: &str) -> Option<Self> {
        ROWS.iter().find(|(_, i)| *i == id).map(|(s, _)| *s)
    }

    fn switch(self) -> bool {
        matches!(
            self,
            Self::StartupForm
                | Self::DefaultSendMode
                | Self::ToolDetails
                | Self::ThinkingDetails
                | Self::Mouse
                | Self::Notify
                | Self::AcpSessions
                | Self::PromptSuggestion
        )
    }

    fn prompt_field(self) -> Option<PromptField> {
        match self {
            Self::BasePrompt => Some(PromptField::Base),
            Self::SummaryPrompt => Some(PromptField::Summary),
            Self::SkillsPrompt => Some(PromptField::Skills),
            _ => None,
        }
    }
}

fn prompt_row(field: PromptField) -> Setting {
    match field {
        PromptField::Base => Setting::BasePrompt,
        PromptField::Summary => Setting::SummaryPrompt,
        PromptField::Skills => Setting::SkillsPrompt,
    }
}

fn prompt_label(field: PromptField) -> &'static str {
    match field {
        PromptField::Base => "Base prompt",
        PromptField::Summary => "Compaction prompt",
        PromptField::Skills => "Skills instructions",
    }
}

const HINT: &str = "↑↓ move · Enter select · ←→/Space change · r reset · Esc close";
const SKILLS_HINT: &str =
    "skills replaces the marker and call shape; the skill tool and list stay · r reset";
const PROMPT_HINT: &str = "↑↓ move · Enter edit · r reset · Esc close";

fn hint_for(setting: Setting) -> &'static str {
    if setting == Setting::Compaction {
        "Enter edit · r reset"
    } else if setting == Setting::SkillsPrompt {
        SKILLS_HINT
    } else if setting.prompt_field().is_some() {
        PROMPT_HINT
    } else {
        HINT
    }
}

fn compaction_hint(available: bool) -> &'static str {
    if available {
        "Enter edit · r reset"
    } else {
        "↑↓ move · Esc close"
    }
}

fn prompt_origin(prompt: Option<bool>) -> String {
    match prompt {
        Some(true) => format!("{} ›", t("custom")),
        Some(false) => format!("{} ›", t("built-in")),
        None => t("Not available").to_owned(),
    }
}

pub struct SettingsPanel {
    list: ListPanel,
    prompts: [Option<bool>; 3],
    compaction: Option<CompactionRow>,
    compaction_edit: Option<LineInput>,
    compaction_error: Option<String>,
}

impl SettingsPanel {
    pub fn new(values: &Values, select: Setting) -> Self {
        let on_off = |on: bool| if on { t("on") } else { t("off") };
        let link = |value: &str| format!("{value} ›");
        let row = |setting: Setting, label: &'static str, value: String| {
            Item::new(setting.id(), t(label), value)
        };
        let mut items = vec![
            Item::heading(t("Interface")),
            row(Setting::Theme, "Theme", link(&values.theme)),
            row(Setting::Language, "Language", link(&values.language)),
            row(
                Setting::StartupForm,
                "Startup UI form",
                if values.fullscreen_default {
                    t("fullscreen")
                } else {
                    t("scrollback")
                }
                .to_owned(),
            ),
            row(
                Setting::DefaultSendMode,
                "Default send mode",
                values.default_send_mode.as_str().to_owned(),
            ),
            row(
                Setting::ToolDetails,
                "Tool details",
                t(values.tool_detail.label()).to_owned(),
            ),
            row(
                Setting::ThinkingDetails,
                "Thinking details",
                if values.thinking_expanded {
                    t("expanded")
                } else {
                    t("collapsed")
                }
                .to_owned(),
            ),
            row(Setting::Mouse, "Mouse", on_off(values.mouse).to_owned()),
            row(
                Setting::Notify,
                "Notify when agent needs you",
                on_off(values.notify).to_owned(),
            ),
            row(
                Setting::AcpSessions,
                "Show ACP sessions",
                on_off(values.acp_sessions).to_owned(),
            ),
        ];
        if values.prompt_suggestion_supported {
            items.push(row(
                Setting::PromptSuggestion,
                "Prompt suggestion",
                match values.prompt_suggestion {
                    Some(on) => on_off(on).to_owned(),
                    None => t("Not available").to_owned(),
                },
            ));
        }
        {
            let detail = values
                .compaction
                .map_or_else(|| t("Not available").to_owned(), |row| row.detail());
            items.push(row(Setting::Compaction, "Compaction window", detail));
        }
        items.push(Item::heading(t("Prompts")));
        for (index, field) in PromptField::ALL.into_iter().enumerate() {
            items.push(row(
                prompt_row(field),
                prompt_label(field),
                prompt_origin(values.prompts[index]),
            ));
        }
        items.extend([
            Item::heading(t("Permissions")),
            row(Setting::Permission, "Permission", link(&values.permission)),
            row(Setting::AutoReview, "Auto-review model", link("")),
            row(Setting::Isolation, "Command sandbox", link("")),
        ]);
        items.push(Item::heading(t("Tools")));
        items.push(row(Setting::ToolMode, "Tool mode", link(&values.tool_mode)));
        if crate::commands::sharing::installed() {
            items.push(Item::heading(t("This computer")));
            items.push(row(Setting::RemoteAccess, "Remote access", link("")));
        }
        let mut list = ListPanel::new("Settings", HINT, "", "", "", false).without_filter();
        list.set_items(Ok(items), Some(select.id()));
        let hint = if select == Setting::Compaction {
            compaction_hint(values.compaction.is_some())
        } else {
            hint_for(select)
        };
        list.set_hint(t(hint).to_owned());
        Self {
            list,
            prompts: values.prompts,
            compaction: values.compaction,
            compaction_edit: None,
            compaction_error: None,
        }
    }

    pub fn paste(&mut self, text: &str) {
        if self.compaction_edit.is_some() {
            let input = self.compaction_edit.as_mut().expect("checked");
            input.paste(text);
            self.sync_edit();
        } else {
            self.list.paste(text);
        }
    }

    fn sync_edit(&mut self) {
        let input = self.compaction_edit.as_ref().expect("the editor is open");
        self.list.set_row_edit(
            Setting::Compaction.id(),
            Some(crate::ui::rows::RowEdit::new(input.text(), input.cursor())),
        );
        self.compaction_error = None;
    }

    fn close_edit(&mut self) {
        self.compaction_edit = None;
        self.compaction_error = None;
        self.list.set_row_edit(Setting::Compaction.id(), None);
        let detail = self
            .compaction
            .map_or_else(|| t("Not available").to_owned(), |row| row.detail());
        self.list.set_detail(Setting::Compaction.id(), detail);
        self.set_hint();
    }

    pub fn cancel_compaction_edit(&mut self) {
        if self.compaction_edit.is_some() {
            self.close_edit();
        }
    }

    pub fn set_compaction(&mut self, state: CompactionRow) {
        self.compaction = Some(state);
        if self.compaction_edit.is_none() {
            let detail = self
                .compaction
                .map_or_else(|| t("Not available").to_owned(), |row| row.detail());
            self.list.set_detail(Setting::Compaction.id(), detail);
            if self.selected() == Setting::Compaction {
                self.set_hint();
            }
        }
    }

    pub fn set_compaction_unavailable(&mut self) {
        self.compaction = None;
        if self.compaction_edit.is_some() {
            self.close_edit();
        }
        self.list
            .set_detail(Setting::Compaction.id(), t("Not available"));
        if self.selected() == Setting::Compaction {
            self.set_hint();
        }
    }

    pub fn set_prompt_suggestion(&mut self, enabled: bool) {
        let value = if enabled { t("on") } else { t("off") };
        self.list.set_detail(Setting::PromptSuggestion.id(), value);
    }

    pub fn set_prompt_suggestion_unavailable(&mut self) {
        self.list
            .set_detail(Setting::PromptSuggestion.id(), t("Not available"));
    }

    pub fn set_prompts(&mut self, setting: &PromptSetting) {
        for (index, field) in PromptField::ALL.into_iter().enumerate() {
            self.prompts[index] = Some(setting.text(field).is_some());
            self.list
                .set_detail(prompt_row(field).id(), prompt_origin(self.prompts[index]));
        }
    }

    pub fn set_tool_mode(&mut self, value: &str) {
        self.list
            .set_detail(Setting::ToolMode.id(), format!("{value} ›"));
    }

    pub fn set_prompts_unavailable(&mut self) {
        self.prompts = [None; 3];
        for field in PromptField::ALL {
            self.list
                .set_detail(prompt_row(field).id(), t("Not available"));
        }
    }

    pub fn selected(&self) -> Setting {
        self.list
            .selected_id()
            .and_then(|id| Setting::of(&id))
            .unwrap()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        if self.compaction_edit.is_some() {
            match key.code {
                KeyCode::Enter => {
                    let text = self
                        .compaction_edit
                        .as_ref()
                        .expect("checked")
                        .text()
                        .to_owned();
                    let trimmed = text.trim();
                    if !trimmed.is_empty()
                        && let Err(error) =
                            dim_agent_types::compaction_settings::CompactionWindowSpec::parse(
                                trimmed,
                            )
                    {
                        self.compaction_error = Some(error.to_string());
                        return Effect::None;
                    }
                    self.close_edit();
                    return Effect::SaveCompaction(text);
                }
                KeyCode::Esc => {
                    self.close_edit();
                    return Effect::None;
                }
                _ => {
                    let input = self.compaction_edit.as_mut().expect("checked");
                    input.handle_key(key);
                    self.sync_edit();
                    return Effect::None;
                }
            }
        }
        let setting = self.selected();
        if setting == Setting::Compaction && self.compaction.is_some() {
            if key.mods.0 == 0 && key.code == KeyCode::Char('r') {
                return Effect::ResetCompaction;
            }
            if key.mods.0 == 0 && key.code == KeyCode::Enter {
                let exact = self.compaction.and_then(|row| row.entry);
                let input = LineInput::new(&exact.map_or(String::new(), |spec| spec.display()));
                self.compaction_edit = Some(input);
                self.compaction_error = None;
                self.sync_edit();
                self.list
                    .set_detail(Setting::Compaction.id(), String::new());
                self.list
                    .set_hint(t("Enter save the saved preference · Esc cancel").to_owned());
                return Effect::None;
            }
        }
        if let Some(field) = setting.prompt_field() {
            let custom = PromptField::ALL
                .iter()
                .position(|candidate| *candidate == field)
                .and_then(|index| self.prompts[index])
                == Some(true);
            if key.mods.0 == 0 && key.code == KeyCode::Char('r') && custom {
                return Effect::ResetPrompt(field);
            }
        }
        if setting.switch()
            && key.mods.0 == 0
            && matches!(
                key.code,
                KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
            )
        {
            return Effect::Setting(setting);
        }
        let event = self.list.handle_key(key);
        self.set_hint();
        match event {
            Event::Close => Effect::Close,
            Event::Pick { id, .. } => match Setting::of(&id) {
                Some(setting) => match setting.prompt_field() {
                    Some(field) => Effect::EditPrompt(field),
                    None => Effect::Setting(setting),
                },
                None => Effect::None,
            },
            Event::None | Event::Refresh => Effect::None,
        }
    }

    fn set_hint(&mut self) {
        let selected = self.selected();
        let hint = if selected == Setting::Compaction {
            compaction_hint(self.compaction.is_some())
        } else {
            hint_for(selected)
        };
        self.list.set_hint(t(hint).to_owned());
    }

    pub fn cursor(&self, width: usize) -> Option<(usize, usize)> {
        self.compaction_edit.as_ref()?;

        self.list.cursor(width)
    }

    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        let footer = self
            .compaction_error
            .as_ref()
            .map(|error| {
                let inner = width.saturating_sub(4).max(1);
                vec![crate::ui::theme::ansi::fg(
                    &crate::ui::text::truncate_cells(
                        &tf("Compaction window: {error}", &[("error", error)]),
                        inner,
                    ),
                    &p.danger,
                )]
            })
            .unwrap_or_default();
        self.list.render_with_footer(width, rows, p, &footer)
    }
}
