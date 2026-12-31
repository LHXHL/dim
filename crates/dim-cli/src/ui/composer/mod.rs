pub mod history;
pub mod mentions;
pub mod palette;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::StatefulWidgetRef;
use xai_ratatui_textarea::{ElementId, ElementKind, TextArea, TextAreaState};

use crate::media::attachments::{MAX_IMAGES, SentFile, file_link};
use crate::model::session::DraftPart;
use crate::ui::i18n::{t, tf};
use crate::ui::render::markdown::{Cell, cells_to_ansi};
use crate::ui::terminal::{KeyCode, KeyEvent, Modifiers, to_crossterm};
use crate::ui::theme::Palette;
pub use crate::ui::update_drafts::Shell;
use crate::ui::update_drafts::{DraftElementSnapshot, DraftSnapshot, DraftTokenSnapshot};
use palette::PaletteState;

pub const MAX_INPUT_ROWS: usize = 7;
const MULTILINE_PASTE_MIN_LINES: usize = 4;
const MULTILINE_PASTE_MIN_CHARS: usize = 201;
const LONG_TEXT_PASTE_MIN_CHARS: usize = 5000;
const TOKEN_KIND: ElementKind = ElementKind(1);
const COMMAND_TRIGGER: ElementKind = ElementKind(2);

#[derive(Debug, Clone)]
struct Token {
    id: ElementId,
    label: String,
    buffer: String,
    content: String,
    block: Option<dim_agent_types::ContentBlock>,
    file: Option<std::path::PathBuf>,
    target_image: Option<bool>,
    details: String,
}

fn newline_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Enter
        && (key.mods.contains(Modifiers::SHIFT) || key.mods.contains(Modifiers::ALT))
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Handled,
    Submit(String),
    SubmitDraft {
        text: String,
        parts: Vec<DraftPart>,
        files: Vec<SentFile>,
    },
    Shell {
        command: String,
        shell: Shell,
    },
    Command {
        name: String,
        args: String,
    },
    Rejected(String),
    Pass,
}

pub(super) struct SavedDraft {
    area: TextArea,
    state: TextAreaState,
    tokens: Vec<Token>,
    shell: Option<Shell>,
    skill_draft: bool,
    recalled: Option<String>,
    saved_draft: String,
    saved_shell: Option<Shell>,
}

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut at = offset.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn is_command_entry(area: &TextArea, shell: Option<Shell>) -> bool {
    let text = area.text();
    shell.is_none()
        && area.elements().first().is_some_and(|element| {
            element.kind == COMMAND_TRIGGER
                && element.range.start == text.len() - text.trim_start().len()
        })
}

pub(super) fn is_branch_command_text(text: &str) -> bool {
    text.trim_start()
        .strip_prefix("/branch")
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

impl SavedDraft {
    #[cfg(test)]
    pub(super) fn text(&self) -> &str {
        self.area.text()
    }

    pub(super) fn is_branch_command(&self) -> bool {
        is_command_entry(&self.area, self.shell) && is_branch_command_text(self.area.text())
    }

    pub(super) fn snapshot(&self) -> DraftSnapshot {
        let elements = self
            .area
            .elements()
            .iter()
            .map(|element| {
                let token = self
                    .tokens
                    .iter()
                    .find(|token| token.id == element.id)
                    .map(|token| DraftTokenSnapshot {
                        label: token.label.clone(),
                        buffer: token.buffer.clone(),
                        content: token.content.clone(),
                        block: token.block.clone(),
                        file: token.file.clone(),
                        target_image: token.target_image,
                        details: token.details.clone(),
                    });
                DraftElementSnapshot {
                    start: element.range.start,
                    end: element.range.end,
                    kind: element.kind.0,
                    token,
                }
            })
            .collect();
        DraftSnapshot {
            text: self.area.text().to_owned(),
            cursor: self.area.cursor(),
            scroll: self.state.scroll,
            elements,
            shell: self.shell,
            skill_draft: self.skill_draft,
            recalled: self.recalled.clone(),
            saved_draft: self.saved_draft.clone(),
            saved_shell: self.saved_shell,
        }
    }

    pub(super) fn from_snapshot(snapshot: DraftSnapshot) -> Self {
        let mut area = TextArea::new();
        area.set_text(&snapshot.text);
        let mut tokens = Vec::new();
        for element in snapshot.elements {
            if element.kind != TOKEN_KIND.0 && element.kind != COMMAND_TRIGGER.0 {
                continue;
            }
            let display = if element.kind == COMMAND_TRIGGER.0 {
                Some(Line::raw("/"))
            } else {
                element.token.as_ref().map(|token| token_line(&token.label))
            };
            let Some(id) = area.restore_element(
                element.start..element.end,
                ElementKind(element.kind),
                display,
            ) else {
                continue;
            };
            if element.kind == TOKEN_KIND.0
                && let Some(token) = element.token
            {
                tokens.push(Token {
                    id,
                    label: token.label,
                    buffer: token.buffer,
                    content: token.content,
                    block: token.block,
                    file: token.file,
                    target_image: token.target_image,
                    details: token.details,
                });
            }
        }
        let cursor = clamp_char_boundary(area.text(), snapshot.cursor);
        area.set_cursor(cursor);
        Self {
            area,
            state: TextAreaState {
                scroll: snapshot.scroll,
            },
            tokens,
            shell: snapshot.shell,
            skill_draft: snapshot.skill_draft,
            recalled: snapshot.recalled,
            saved_draft: snapshot.saved_draft,
            saved_shell: snapshot.saved_shell,
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct DraftState {
    text: String,
    elements: Vec<(std::ops::Range<usize>, ElementKind)>,
    shell: Option<Shell>,
    skill_draft: bool,
    history_index: Option<usize>,
}

fn clone_area_and_tokens(area: &TextArea, tokens: &[Token]) -> (TextArea, Vec<Token>) {
    let mut cloned = TextArea::new();
    cloned.set_text(area.text());
    let mut cloned_tokens = Vec::with_capacity(tokens.len());
    for element in area.elements() {
        let Some(id) =
            cloned.restore_element(element.range.clone(), element.kind, element.display.clone())
        else {
            continue;
        };
        if let Some(token) = tokens.iter().find(|token| token.id == element.id) {
            let mut token = token.clone();
            token.id = id;
            cloned_tokens.push(token);
        }
    }
    cloned.set_cursor(area.cursor());
    (cloned, cloned_tokens)
}

impl Clone for SavedDraft {
    fn clone(&self) -> Self {
        let (area, tokens) = clone_area_and_tokens(&self.area, &self.tokens);
        Self {
            area,
            state: self.state,
            tokens,
            shell: self.shell,
            skill_draft: self.skill_draft,
            recalled: self.recalled.clone(),
            saved_draft: self.saved_draft.clone(),
            saved_shell: self.saved_shell,
        }
    }
}

pub struct Composer {
    area: TextArea,
    state: TextAreaState,
    pub(super) skill_draft: bool,
    tokens: Vec<Token>,
    history: Vec<String>,
    history_index: Option<usize>,
    saved_draft: String,
    shell: Option<Shell>,
    saved_shell: Option<Shell>,
    palette: PaletteState,
    skill_query_start: Option<usize>,
    palette_return: Option<(String, usize)>,
    context: crate::ui::commands::Context,
    skills: Vec<palette::Skill>,
    accepts_images: bool,
    mentions: Option<mentions::Mentions>,
    remote: Option<mentions::Remote>,
    names_root: bool,
    picker: mentions::Picker,
}

impl Composer {
    pub fn new(history: Vec<String>) -> Self {
        Self {
            area: TextArea::new(),
            state: TextAreaState::default(),
            skill_draft: false,
            tokens: Vec::new(),
            history,
            history_index: None,
            saved_draft: String::new(),
            shell: None,
            saved_shell: None,
            palette: PaletteState::default(),
            skill_query_start: None,
            palette_return: None,
            context: crate::ui::commands::Context::default(),
            skills: Vec::new(),
            accepts_images: true,
            mentions: None,
            remote: None,
            names_root: false,
            picker: mentions::Picker::default(),
        }
    }

    pub fn set_remote(
        &mut self,
        target: std::sync::Arc<crate::commands::devices::Target>,
        cwd: String,
    ) {
        self.remote = Some(mentions::Remote::new(target, cwd));
    }
    pub fn set_remote_cwd(&mut self, cwd: &str) {
        if let Some(remote) = &mut self.remote {
            remote.set_cwd(cwd)
        }
    }

    pub fn set_root(&mut self, root: std::path::PathBuf) {
        if self.mentions.as_ref().is_none_or(|m| m.root() != root) {
            self.mentions = Some(mentions::Mentions::new(root));
        }
    }

    pub fn name_root(&mut self, named: bool) {
        self.names_root = named;
    }

    pub fn set_accepts_images(&mut self, accepts: bool) {
        if self.accepts_images == accepts {
            return;
        }
        self.accepts_images = accepts;
        self.renumber();
    }

    pub fn set_context(&mut self, context: crate::ui::commands::Context) {
        self.context = context;
    }

    pub(super) fn has_draft(&self) -> bool {
        !self.is_empty() || self.shell.is_some() || self.skill_draft || self.history_index.is_some()
    }

    pub(super) fn clone_draft(&self) -> Option<SavedDraft> {
        if !self.has_draft() {
            return None;
        }
        let (area, tokens) = clone_area_and_tokens(&self.area, &self.tokens);
        Some(SavedDraft {
            recalled: self.history_index.map(|i| {
                self.history.get(i).cloned().unwrap_or_else(|| {
                    format!("{}{}", self.shell.map_or("", Shell::prefix), self.text())
                })
            }),
            area,
            saved_draft: self.saved_draft.clone(),
            saved_shell: self.saved_shell,
            state: self.state,
            tokens,
            shell: self.shell,
            skill_draft: self.skill_draft,
        })
    }

    pub(super) fn draft_state(&self) -> DraftState {
        DraftState {
            text: self.area.text().to_owned(),
            elements: self
                .area
                .elements()
                .iter()
                .map(|element| (element.range.clone(), element.kind))
                .collect(),
            shell: self.shell,
            skill_draft: self.skill_draft,
            history_index: self.history_index,
        }
    }

    pub(super) fn clear_saved_draft(&mut self) {
        self.saved_draft.clear();
        self.saved_shell = None;
    }

    pub(super) fn take_draft(&mut self) -> Option<SavedDraft> {
        if !self.has_draft() {
            return None;
        }
        Some(SavedDraft {
            recalled: self.history_index.take().map(|i| {
                self.history.get(i).cloned().unwrap_or_else(|| {
                    format!("{}{}", self.shell.map_or("", Shell::prefix), self.text())
                })
            }),
            area: std::mem::replace(&mut self.area, TextArea::new()),
            saved_draft: std::mem::take(&mut self.saved_draft),
            saved_shell: self.saved_shell.take(),
            state: std::mem::take(&mut self.state),
            tokens: std::mem::take(&mut self.tokens),
            shell: self.shell.take(),
            skill_draft: std::mem::take(&mut self.skill_draft),
        })
    }

    pub(super) fn put_draft(&mut self, draft: SavedDraft) {
        self.skill_query_start = None;
        self.history_index = draft.recalled.map(|entry| {
            self.history
                .iter()
                .position(|h| h == &entry)
                .unwrap_or(self.history.len())
        });
        self.saved_draft = draft.saved_draft;
        self.saved_shell = draft.saved_shell;
        self.area = draft.area;
        self.area.set_cursor(self.area.text().len());
        self.state = draft.state;
        self.tokens = draft.tokens;
        self.shell = draft.shell;
        self.skill_draft = draft.skill_draft;
        self.renumber();
    }

    pub(super) fn put_draft_at_cursor(&mut self, draft: SavedDraft) {
        let cursor = draft.area.cursor();
        self.put_draft(draft);
        let clamped = clamp_char_boundary(self.area.text(), cursor);
        self.area.set_cursor(clamped);
    }

    pub(super) fn with_saved_draft<R>(
        &mut self,
        draft: &mut Option<Box<SavedDraft>>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let area = std::mem::replace(&mut self.area, TextArea::new());
        let state = std::mem::take(&mut self.state);
        let tokens = std::mem::take(&mut self.tokens);
        let shell = self.shell.take();
        let skill_draft = std::mem::take(&mut self.skill_draft);
        let history_index = self.history_index.take();
        let saved_draft = std::mem::take(&mut self.saved_draft);
        let saved_shell = self.saved_shell.take();
        let palette = std::mem::take(&mut self.palette);
        let skill_query_start = self.skill_query_start.take();
        let palette_return = self.palette_return.take();
        let picker = std::mem::take(&mut self.picker);

        if let Some(target) = draft.take() {
            self.put_draft(*target);
        }
        let result = f(self);
        *draft = self.take_draft().map(Box::new);

        self.area = area;
        self.state = state;
        self.tokens = tokens;
        self.shell = shell;
        self.skill_draft = skill_draft;
        self.history_index = history_index;
        self.saved_draft = saved_draft;
        self.saved_shell = saved_shell;
        self.palette = palette;
        self.skill_query_start = skill_query_start;
        self.palette_return = palette_return;
        self.picker = picker;
        result
    }

    pub fn set_draft(&mut self, text: &str) {
        self.clear();
        self.area.set_text(text);
        self.area.set_cursor(text.len());
    }

    pub(super) fn set_command_draft(&mut self, text: &str) {
        self.set_draft(text);
        let trimmed = text.trim_start();
        if trimmed.starts_with('/') {
            let start = text.len() - trimmed.len();
            self.area
                .restore_element(start..start + 1, COMMAND_TRIGGER, Some(Line::raw("/")));
        }
    }

    pub fn restore(&mut self, input: dim_agent_types::UserInput) {
        self.shell = None;
        self.area.set_cursor(self.area.text().len());
        if !self.area.text().trim().is_empty() {
            self.area.insert_str("\n");
        }
        self.insert_message(input, &[]);
    }

    pub(super) fn insert_message(&mut self, input: dim_agent_types::UserInput, files: &[SentFile]) {
        self.skill_query_start = None;
        let mut files = files.iter().peekable();
        let mut previous_text = false;
        for (index, block) in input.content.into_iter().enumerate() {
            match block {
                dim_agent_types::ContentBlock::Text { text } => {
                    if dim_agent_types::markup::runtime_context(index, &text) {
                        continue;
                    }
                    if previous_text {
                        self.area.insert_str("\n");
                    }
                    let mut at = 0;
                    while let Some(file) = files.peek()
                        && file.block == index
                        && let Some(before) = text.get(at..file.byte_offset)
                        && text[file.byte_offset..].starts_with(&file.link)
                    {
                        self.area.insert_str(before);
                        let label = format!(
                            "[{}]",
                            file.path.file_name().unwrap_or_default().to_string_lossy()
                        );
                        self.insert_token(
                            label,
                            file.link.clone(),
                            None,
                            Some(file.path.clone()),
                            String::new(),
                        );
                        at = file.byte_offset + file.link.len();
                        files.next();
                    }
                    self.area.insert_str(&text[at..]);
                    previous_text = true;
                }
                block => {
                    previous_text = false;
                    let buffer = block.text().unwrap_or("[Image]").to_owned();
                    let id =
                        self.area
                            .insert_element(&buffer, TOKEN_KIND, Some(token_line(&buffer)));
                    self.tokens.push(Token {
                        id,
                        label: buffer.clone(),
                        buffer,
                        content: block.text().unwrap_or_default().to_owned(),
                        block: Some(block),
                        file: None,
                        target_image: None,
                        details: String::new(),
                    });
                }
            }
        }
        self.renumber();
    }

    pub fn restore_draft(&mut self, parts: Vec<DraftPart>) {
        self.shell = None;
        self.area.set_cursor(self.area.text().len());
        if !self.area.text().is_empty() {
            self.area.insert_str("\n");
        }
        for part in parts {
            let (buffer, content, block) = match part {
                DraftPart::File {
                    path,
                    label,
                    target_image,
                } => {
                    let content = file_link(&label, &path);
                    self.insert_token(label, content, None, Some(path), String::new());
                    self.tokens.last_mut().expect("inserted token").target_image =
                        target_image.then_some(true);
                    continue;
                }
                DraftPart::Text(text) => {
                    self.area.insert_str(&text);
                    continue;
                }
                DraftPart::Paste(text) => (
                    tf(
                        "[... {count} lines]",
                        &[("count", &text.split('\n').count().to_string())],
                    ),
                    text,
                    None,
                ),
                DraftPart::Block(block) => (
                    block.text().unwrap_or("[Image]").to_owned(),
                    block.text().unwrap_or_default().to_owned(),
                    Some(block),
                ),
            };
            let id = self
                .area
                .insert_element(&buffer, TOKEN_KIND, Some(token_line(&buffer)));
            self.tokens.push(Token {
                id,
                label: buffer.clone(),
                buffer,
                content,
                block,
                file: None,
                target_image: None,
                details: String::new(),
            });
        }
        self.renumber();
    }

    pub fn restore_at(&mut self, at: usize, input: dim_agent_types::UserInput) -> usize {
        self.shell = None;
        let mut at = at.min(self.area.text().len());
        let followed = at < self.area.text().len();
        let mut inserted = false;
        let mut previous_text = false;
        for (index, block) in input.content.into_iter().enumerate() {
            match block {
                dim_agent_types::ContentBlock::Text { text } => {
                    if dim_agent_types::markup::runtime_context(index, &text) {
                        continue;
                    }
                    at = self.open_message(at, &mut inserted);
                    if previous_text {
                        self.area.insert_str_at(at, "\n");
                        at += 1;
                    }
                    self.area.insert_str_at(at, &text);
                    at += text.len();
                    previous_text = true;
                }
                block => {
                    at = self.open_message(at, &mut inserted);
                    previous_text = false;
                    let buffer = block.text().unwrap_or("[Image]").to_owned();
                    let id = self.area.replace_range_with_element(
                        at..at,
                        &buffer,
                        TOKEN_KIND,
                        Some(token_line(&buffer)),
                    );
                    at += buffer.len();
                    self.tokens.push(Token {
                        id,
                        label: buffer.clone(),
                        buffer,
                        content: block.text().unwrap_or_default().to_owned(),
                        block: Some(block),
                        file: None,
                        target_image: None,
                        details: String::new(),
                    });
                }
            }
        }
        if inserted && followed {
            self.area.insert_str_at(at, "\n");
            at += 1;
        }
        self.area.set_cursor(self.area.text().len());
        self.renumber();
        at
    }

    fn open_message(&mut self, at: usize, inserted: &mut bool) -> usize {
        if *inserted {
            return at;
        }
        *inserted = true;
        if at == 0 || self.area.text()[..at].ends_with('\n') {
            return at;
        }
        self.area.insert_str_at(at, "\n");
        at + 1
    }

    pub fn quote(&mut self, text: &str) -> bool {
        let text = text.replace("\r\n", "\n");
        let text = text.trim_suffix('\n');
        if self.shell.is_some() || text.is_empty() {
            return false;
        }
        let quote: String = text
            .split('\n')
            .map(|line| match line {
                "" => ">\n".to_owned(),
                line => format!("> {line}\n"),
            })
            .collect();
        let draft = self.area.text();
        let gap = if draft.is_empty() || draft.ends_with("\n\n") {
            ""
        } else if draft.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        let end = draft.len();
        self.area.set_cursor(end);
        self.area.insert_str(&format!("{gap}{quote}\n"));
        true
    }

    pub fn set_skills(&mut self, skills: Vec<palette::Skill>) {
        self.skills = skills;
    }

    pub fn text(&self) -> &str {
        self.area.text()
    }

    pub fn is_empty(&self) -> bool {
        self.area.text().is_empty()
    }

    pub fn shell(&self) -> Option<Shell> {
        self.shell
    }

    pub fn clear(&mut self) {
        self.area.set_text("");
        self.skill_draft = false;
        self.tokens.clear();
        self.history_index = None;
        self.saved_draft.clear();
        self.shell = None;
        self.saved_shell = None;
        self.palette = PaletteState::default();
        self.skill_query_start = None;
        self.palette_return = None;
        self.picker = mentions::Picker::default();
        self.state = TextAreaState::default();
    }

    pub fn push_history(&mut self, entry: &str) {
        if entry.is_empty() {
            return;
        }
        self.history.retain(|existing| existing != entry);
        self.history.push(entry.to_owned());
        let skip = self.history.len().saturating_sub(10);
        self.history.drain(..skip);
    }

    fn palette_query(&self) -> Option<&str> {
        self.skill_query()
            .or_else(|| self.slash_palette_open().then(|| self.area.text()))
    }

    fn skill_query(&self) -> Option<&str> {
        let start = self.skill_query_start?;
        let query = self.area.text().get(start..self.area.cursor())?;
        (query.starts_with('$') && !query.contains(char::is_whitespace)).then_some(query)
    }

    pub(super) fn command_entry(&self) -> bool {
        is_command_entry(&self.area, self.shell)
    }

    pub(super) fn slash_palette_open(&self) -> bool {
        let text = self.area.text();
        self.command_entry() && !text.contains(char::is_whitespace)
    }

    pub fn palette_open(&self) -> bool {
        self.palette_query().is_some()
    }

    pub(crate) fn take_palette_return(&mut self) -> Option<(String, usize)> {
        self.palette_return.take()
    }

    pub(crate) fn restore_palette(&mut self, query: &str, selected: usize) {
        let text = format!("/{query}");
        self.set_command_draft(&text);
        self.palette.set_query(&text);
        self.palette.selected = selected;
    }

    pub(crate) fn palette_rows(&self) -> Vec<crate::ui::rows::Row> {
        palette::rows_for(
            self.palette_query().unwrap_or(""),
            self.context,
            &self.skills,
        )
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        self.handle_key_with_triggers(key, true)
    }

    pub(super) fn handle_key_with_triggers(&mut self, key: KeyEvent, triggers: bool) -> Outcome {
        let plain = key.mods.0 & !Modifiers::SHIFT.0 == 0;
        let ctrl_only = key.mods.contains(Modifiers::CTRL) && key.mods.0 == Modifiers::CTRL.0;

        if self.palette_open()
            && let Some(outcome) = self.palette_key(key)
        {
            return outcome;
        }
        if let Some(outcome) = self.mention_key(key) {
            return outcome;
        }
        if key.code == KeyCode::Char('$') && plain && self.shell.is_none() {
            let start = self
                .area
                .selection_range()
                .map_or_else(|| self.area.cursor(), |range| range.start);
            if start == 0 || self.area.text()[..start].ends_with(char::is_whitespace) {
                self.area.insert_str_replacing_selection("$");
                self.prune_tokens();
                self.skill_query_start = Some(start);
                self.palette = PaletteState::default();
                return Outcome::Handled;
            }
        }
        if triggers && self.area.text().is_empty() {
            match key.code {
                KeyCode::Char('/') if plain && self.shell.is_none() => {
                    self.area
                        .insert_element("/", COMMAND_TRIGGER, Some(Line::raw("/")));
                    return Outcome::Handled;
                }
                KeyCode::Char('!') if plain && self.shell != Some(Shell::Private) => {
                    self.shell = Some(match self.shell {
                        None => Shell::Recorded,
                        Some(_) => Shell::Private,
                    });
                    return Outcome::Handled;
                }
                KeyCode::Backspace if key.mods.0 == 0 && self.shell.is_some() => {
                    self.shell = match self.shell {
                        Some(Shell::Private) => Some(Shell::Recorded),
                        _ => None,
                    };
                    return Outcome::Handled;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Enter if newline_key(&key) => {
                self.insert_newline();
                return Outcome::Handled;
            }
            KeyCode::Char('j') if ctrl_only => {
                self.insert_newline();
                return Outcome::Handled;
            }
            KeyCode::Enter => return self.submit(),
            KeyCode::Up | KeyCode::Down
                if plain
                    && !key.mods.contains(Modifiers::SHIFT)
                    && self.browse_history(key.code == KeyCode::Up, triggers) =>
            {
                return Outcome::Handled;
            }
            _ => {}
        }
        match to_crossterm(key) {
            Some(event) => {
                let cursor = self.area.cursor();
                let len = self.area.text().len();
                self.area.input(event);
                if self.skill_query().is_none()
                    || (self.area.text().len() == len && self.area.cursor() != cursor)
                {
                    self.skill_query_start = None;
                }
                self.prune_tokens();
                Outcome::Handled
            }
            None => Outcome::Pass,
        }
    }

    fn insert_newline(&mut self) {
        self.skill_query_start = None;
        self.area.insert_str("\n");
    }

    fn palette_key(&mut self, key: KeyEvent) -> Option<Outcome> {
        let query = self.palette_query()?.to_owned();
        let (trigger, filter) = query.split_at(1);
        if key.code == KeyCode::Enter && trigger == "/" && self.exact_hidden(filter) {
            return Some(self.submit());
        }
        self.palette.set_query(&query);
        let rows = self.palette_rows();
        let ctrl_only = key.mods.contains(Modifiers::CTRL) && key.mods.0 == Modifiers::CTRL.0;
        match key.code {
            KeyCode::Up if key.mods.0 == 0 => {
                self.palette.step(-1, &rows);
                Some(Outcome::Handled)
            }
            KeyCode::Down if key.mods.0 == 0 => {
                self.palette.step(1, &rows);
                Some(Outcome::Handled)
            }
            KeyCode::Char('p') if ctrl_only => {
                self.palette.step(-1, &rows);
                Some(Outcome::Handled)
            }
            KeyCode::Char('n') if ctrl_only => {
                self.palette.step(1, &rows);
                Some(Outcome::Handled)
            }
            KeyCode::Esc => {
                if trigger == "$" {
                    self.skill_query_start = None;
                } else if filter.is_empty() {
                    self.clear();
                } else {
                    self.restore_palette("", 0);
                }
                Some(Outcome::Handled)
            }
            KeyCode::Enter => {
                let row = rows.get(self.palette.current(&rows));
                if matches!(
                    row,
                    Some(row) if matches!(row.kind, crate::ui::rows::Kind::Skill { .. })
                ) && newline_key(&key)
                {
                    return None;
                }
                let navigated = self.palette.navigated();
                let filter = filter.to_lowercase();
                let available_prefix = trigger == "/"
                    && crate::ui::commands::COMMANDS.iter().any(|command| {
                        command.slash
                            && command.available(self.context)
                            && (command.name.starts_with(&filter)
                                || command
                                    .aliases
                                    .iter()
                                    .any(|alias| alias.starts_with(&filter)))
                    });
                // Enter dispatches the highlighted row when it can run now —
                // including an explicitly navigated selection. Otherwise, when
                // no available command name or alias starts with the filter,
                // the typed prefix resolves to the best context-hidden
                // command: bare ones dispatch with the context refusal as
                // feedback, argument ones complete with a trailing space.
                let hidden = if trigger == "/" && !navigated && !available_prefix {
                    palette::ranked_commands(&filter)
                        .first()
                        .copied()
                        .filter(|command| !command.available(self.context))
                } else {
                    None
                };
                let hidden_row = hidden.map(|command| crate::ui::rows::Row {
                    kind: crate::ui::rows::Kind::Command(command),
                    label: String::new(),
                    detail: String::new(),
                    key: None,
                    active: false,
                });
                let dispatchable = match &hidden_row {
                    Some(hidden) => Self::row_command(hidden, &filter),
                    None => row.and_then(|row| Self::row_command(row, &filter)),
                };
                if let Some(command) = dispatchable {
                    let name = command.name.to_owned();
                    let menu = (filter.to_owned(), self.palette.current(&rows));
                    self.clear();
                    self.palette_return = Some(menu);
                    return Some(Outcome::Command {
                        name,
                        args: String::new(),
                    });
                }
                if let Some(row) = hidden_row.as_ref().or(row) {
                    return Some(self.complete_row(row));
                }
                (trigger == "$" && !newline_key(&key)).then_some(Outcome::Handled)
            }
            KeyCode::Tab => {
                let row = rows.get(self.palette.current(&rows))?;
                if !row.selectable() {
                    return Some(Outcome::Handled);
                }
                Some(self.complete_row(row))
            }
            _ => None,
        }
    }

    fn exact_hidden(&self, query: &str) -> bool {
        crate::ui::commands::COMMANDS.iter().any(|command| {
            command.slash
                && !command.listed(self.context)
                && (command.name == query || command.aliases.contains(&query))
        })
    }

    fn row_command(
        row: &crate::ui::rows::Row,
        query: &str,
    ) -> Option<&'static crate::ui::commands::Command> {
        let crate::ui::rows::Kind::Command(command) = &row.kind else {
            return None;
        };
        if command.requires_exact_name && query != command.name && !command.aliases.contains(&query)
        {
            return None;
        }
        if (command.argument.is_some() && !command.argument_optional)
            || matches!(command.name, "goal" | "loop")
        {
            return None;
        }
        Some(command)
    }

    fn complete_row(&mut self, row: &crate::ui::rows::Row) -> Outcome {
        let filled = match &row.kind {
            crate::ui::rows::Kind::Command(command)
                if command.argument.is_some() || command.name == "goal" =>
            {
                format!("/{} ", command.name)
            }
            crate::ui::rows::Kind::Command(command) => format!("/{}", command.name),
            crate::ui::rows::Kind::Skill { reference } => {
                if let Some(query) = self.skill_query() {
                    let end = self.area.cursor();
                    let start = end - query.len();
                    self.skill_query_start = None;
                    self.area
                        .replace_range_with_element(start..end, reference, TOKEN_KIND, None);
                    let cursor = self.area.cursor();
                    match self.area.text()[cursor..].chars().next() {
                        Some(ch) if ch.is_whitespace() => {
                            self.area.set_cursor(cursor + ch.len_utf8());
                        }
                        _ => self.area.insert_str(" "),
                    }
                    self.skill_draft = true;
                } else {
                    self.clear();
                    self.prepend_skill(reference);
                }
                return Outcome::Handled;
            }
            crate::ui::rows::Kind::Heading | crate::ui::rows::Kind::Item => {
                return Outcome::Handled;
            }
        };
        self.set_command_draft(&filled);
        Outcome::Handled
    }

    pub fn prepend_skill(&mut self, reference: &str) {
        self.skill_draft = true;
        self.area.set_cursor(0);
        self.area.insert_element(reference, TOKEN_KIND, None);
        self.area.insert_str(" ");
        self.area.set_cursor(self.area.text().len());
    }

    fn mention(&self) -> Option<mentions::Trigger> {
        if self.shell.is_some()
            || self.palette_open()
            || (self.mentions.is_none() && self.remote.is_none())
        {
            return None;
        }
        let trigger = mentions::trigger(self.area.text(), self.area.cursor())?;
        (self.picker.dismissed.as_ref() != Some(&trigger)).then_some(trigger)
    }

    pub fn mention_open(&self) -> bool {
        self.mention().is_some()
    }

    pub fn mention_tick(&mut self) -> bool {
        self.mention_open()
            && (self.remote.as_mut().is_some_and(|m| m.changed())
                || self.mentions.as_mut().is_some_and(|m| m.changed()))
    }

    pub fn mention_searching(&self) -> bool {
        self.remote.as_ref().is_some_and(|m| m.searching())
            || self.mentions.as_ref().is_some_and(|m| m.searching())
    }

    fn mention_candidates(&mut self, query: &str) -> Vec<mentions::Candidate> {
        self.picker.follow(query);
        if let Some(remote) = &mut self.remote {
            return remote.candidates(query);
        }
        self.mentions
            .as_mut()
            .map(|m| m.candidates(query))
            .unwrap_or_default()
    }

    pub fn mention_key(&mut self, key: KeyEvent) -> Option<Outcome> {
        let trigger = self.mention()?;
        if key.mods.0 != 0 {
            return None;
        }
        match key.code {
            KeyCode::Esc => {
                self.picker.dismissed = Some(trigger);
                Some(Outcome::Handled)
            }
            KeyCode::Up | KeyCode::Down => {
                let len = self.mention_candidates(&trigger.query).len();
                self.picker
                    .step(if key.code == KeyCode::Up { -1 } else { 1 }, len);
                Some(Outcome::Handled)
            }
            KeyCode::Enter | KeyCode::Tab => {
                let mut candidates = self.mention_candidates(&trigger.query);
                if candidates.is_empty() {
                    return self
                        .remote
                        .as_ref()
                        .is_some_and(mentions::Remote::searching)
                        .then_some(Outcome::Handled);
                }
                let candidate =
                    candidates.swap_remove(self.picker.selected.min(candidates.len() - 1));
                if candidate.target_image == Some(true)
                    && self.accepts_images
                    && self.image_count() >= MAX_IMAGES
                {
                    return Some(Outcome::Rejected(
                        t("A submission accepts at most 20 images").to_owned(),
                    ));
                }
                self.accept_mention(&trigger, candidate);
                Some(Outcome::Handled)
            }
            _ => None,
        }
    }

    fn accept_mention(&mut self, trigger: &mentions::Trigger, candidate: mentions::Candidate) {
        let range = trigger.start..self.area.cursor();
        let label = format!("@{}", candidate.text);
        if candidate.dir {
            self.area.replace_range(range.clone(), &label);
            self.area.set_cursor(range.start + label.len());
            return;
        }
        let target_image = candidate.target_image;
        let path = if target_image.is_some() {
            candidate.path
        } else {
            std::path::absolute(&candidate.path).unwrap_or(candidate.path)
        };
        let display = Line::from(Span::styled(
            label.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        ));
        let id = self
            .area
            .replace_range_with_element(range, &label, TOKEN_KIND, Some(display));
        let cursor = self.area.cursor();
        if !self.area.text()[cursor..].starts_with(char::is_whitespace) {
            self.area.insert_str(" ");
        } else {
            self.area.set_cursor(cursor + 1);
        }
        self.tokens.push(Token {
            id,
            content: file_link(&label, &path),
            buffer: label.clone(),
            label,
            block: None,
            file: Some(path),
            target_image,
            details: String::new(),
        });
        self.renumber();
    }

    pub fn mention_panel(&mut self, width: usize, p: &Palette) -> Option<Vec<String>> {
        let trigger = self.mention()?;
        let candidates = self.mention_candidates(&trigger.query);
        let searching = self.mention_searching();
        if let Some(reason) = self.remote.as_ref().and_then(|m| m.result.as_ref().err()) {
            return Some(vec![crate::sanitize::safe_line(t(reason))]);
        }
        let root = self
            .mentions
            .as_ref()
            .filter(|_| self.names_root)
            .map(|m| crate::ui::tilde(&m.root().to_string_lossy()));
        Some(mentions::render(
            &self.picker,
            &candidates,
            searching,
            root.as_deref(),
            width,
            p,
        ))
    }

    pub fn submits(&mut self, key: &KeyEvent) -> bool {
        if key.code != KeyCode::Enter {
            return false;
        }
        if let Some(query) = self.palette_query().map(str::to_owned) {
            let (trigger, filter) = query.split_at(1);
            if trigger == "/" && self.exact_hidden(filter) {
                return true;
            }
            self.palette.set_query(&query);
            let rows = self.palette_rows();
            let row = rows.get(self.palette.current(&rows));
            let navigated = self.palette.navigated();
            let filter = filter.to_lowercase();
            let available_prefix = trigger == "/"
                && crate::ui::commands::COMMANDS.iter().any(|command| {
                    command.slash
                        && command.available(self.context)
                        && (command.name.starts_with(&filter)
                            || command
                                .aliases
                                .iter()
                                .any(|alias| alias.starts_with(&filter)))
                });
            let hidden = if trigger == "/" && !navigated && !available_prefix {
                palette::ranked_commands(&filter)
                    .first()
                    .copied()
                    .filter(|command| !command.available(self.context))
            } else {
                None
            };
            let hidden_row = hidden.map(|command| crate::ui::rows::Row {
                kind: crate::ui::rows::Kind::Command(command),
                label: String::new(),
                detail: String::new(),
                key: None,
                active: false,
            });
            let dispatchable = match &hidden_row {
                Some(hidden) => Self::row_command(hidden, &filter),
                None => row.and_then(|row| Self::row_command(row, &filter)),
            };
            if dispatchable.is_some() {
                return true;
            }
            if hidden_row.is_some() || row.is_some() {
                return false;
            }
            return trigger == "/" && !newline_key(key);
        }
        if self.mention_open()
            && key.mods.0 == 0
            && let Some(trigger) = self.mention()
            && (!self.mention_candidates(&trigger.query).is_empty()
                || self
                    .remote
                    .as_ref()
                    .is_some_and(mentions::Remote::searching))
        {
            return false;
        }
        !newline_key(key)
    }

    pub(crate) fn submit(&mut self) -> Outcome {
        let expanded = self.expanded_text();
        let image_only =
            self.shell.is_none() && self.tokens.iter().any(|token| self.is_image(token));
        if expanded.trim().is_empty() && !image_only {
            return Outcome::Handled;
        }
        if let Some(shell) = self.shell {
            self.clear();
            return Outcome::Shell {
                command: expanded.trim().to_owned(),
                shell,
            };
        }
        if self.command_entry()
            && let Some(rest) = expanded.trim().strip_prefix('/')
        {
            let (name, args) = match rest.split_once(char::is_whitespace) {
                Some((name, args)) => (name, args.trim()),
                None => (rest, ""),
            };
            if let Some(command) = crate::ui::commands::COMMANDS
                .iter()
                .find(|c| c.slash && (c.name == name || c.aliases.contains(&name)))
            {
                if let Some(argument) = command.argument
                    && args.is_empty()
                    && !command.argument_optional
                {
                    return Outcome::Rejected(tf(
                        "/{name} needs {argument}",
                        &[("name", command.name), ("argument", argument)],
                    ));
                }
                if command.argument.is_some()
                    && let Some(image) = self.tokens.iter().find(|token| {
                        token.block.is_some()
                            || (self.remote.is_some()
                                && token.file.is_some()
                                && token.target_image.is_none())
                    })
                {
                    return Outcome::Rejected(tf(
                        "/{name} takes text only; remove {label} to send",
                        &[("name", command.name), ("label", &image.label)],
                    ));
                }
                let outcome = Outcome::Command {
                    name: command.name.to_owned(),
                    args: args.to_owned(),
                };
                self.clear();
                return outcome;
            }
        }
        let mut files = Vec::new();
        let mut parts = match self.parts(&mut files) {
            Ok(parts) => parts,
            Err(reason) => return Outcome::Rejected(reason),
        };
        self.clear();
        if parts.iter().all(|part| matches!(part, DraftPart::Text(_))) {
            if files.is_empty() {
                return Outcome::Submit(expanded);
            }
            let leading = expanded.len() - expanded.trim_start().len();
            for file in &mut files {
                file.byte_offset -= leading;
            }
            parts = vec![DraftPart::Text(expanded.trim().to_owned())];
        }
        Outcome::SubmitDraft {
            text: expanded,
            parts,
            files,
        }
    }

    fn parts(&self, files: &mut Vec<SentFile>) -> Result<Vec<DraftPart>, String> {
        let text = self.area.text();
        let mut elements: Vec<_> = self.area.elements().to_vec();
        elements.sort_by_key(|e| e.range.start);
        let mut parts = Vec::new();
        let mut typed = String::new();
        let mut at = 0;
        for element in elements {
            if element.range.start < at || element.range.end > text.len() {
                continue;
            }
            typed.push_str(&text[at..element.range.start]);
            match self.tokens.iter().find(|t| t.id == element.id) {
                Some(token) => {
                    let part = match (&token.block, &token.file) {
                        (_, Some(_))
                            if token.target_image == Some(false)
                                || (token.target_image.is_some() && !self.accepts_images) =>
                        {
                            typed.push_str(&token.content);
                            at = element.range.end;
                            continue;
                        }
                        (_, Some(path)) if token.target_image == Some(true) => DraftPart::File {
                            path: path.clone(),
                            label: token.buffer.clone(),
                            target_image: true,
                        },
                        (_, Some(path))
                            if self.remote.is_some()
                                && (!self.accepts_images
                                    || (token.block.is_none()
                                        && !crate::media::images::is_image(path))) =>
                        {
                            DraftPart::File {
                                path: path.clone(),
                                label: path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned(),
                                target_image: false,
                            }
                        }
                        (Some(block), None) if block.text().is_some() => {
                            DraftPart::Block(block.clone())
                        }
                        (Some(_), None) if !self.accepts_images => {
                            return Err(tf(
                                "The current model does not accept images; remove {label} to send",
                                &[("label", &token.label)],
                            ));
                        }
                        (Some(block), None) => DraftPart::Block(block.clone()),
                        (Some(block), Some(_)) if self.accepts_images => {
                            DraftPart::Block(block.clone())
                        }
                        (Some(_), Some(_)) => {
                            typed.push_str(&token.content);
                            at = element.range.end;
                            continue;
                        }
                        (None, Some(path))
                            if self.accepts_images && crate::media::images::is_image(path) =>
                        {
                            match crate::media::images::file(path) {
                                Ok(crate::media::images::Item::Image(image)) => {
                                    DraftPart::Block(image.block())
                                }
                                Ok(crate::media::images::Item::Text(_)) => {
                                    typed.push_str(&token.content);
                                    at = element.range.end;
                                    continue;
                                }
                                Err(error) => return Err(format!("{}: {error}", token.label)),
                            }
                        }
                        (None, Some(path)) => {
                            if !token.content.is_empty() && path.is_file() {
                                files.push(SentFile {
                                    block: parts.len(),
                                    byte_offset: typed.len(),
                                    link: token.content.clone(),
                                    path: path.clone(),
                                });
                            }
                            typed.push_str(&token.content);
                            at = element.range.end;
                            continue;
                        }
                        (None, None) => DraftPart::Paste(token.content.clone()),
                    };
                    if !typed.is_empty() {
                        parts.push(DraftPart::Text(std::mem::take(&mut typed)));
                    }
                    parts.push(part);
                }
                None => typed.push_str(&text[element.range.clone()]),
            }
            at = element.range.end;
        }
        typed.push_str(&text[at..]);
        if !typed.is_empty() {
            parts.push(DraftPart::Text(typed));
        }
        Ok(parts)
    }

    pub fn plan_files(&self, paths: &[std::path::PathBuf]) -> Result<Vec<PlannedFile>, String> {
        let mut images = self.image_count();
        let mut plan = Vec::new();
        for path in paths {
            if self.remote.is_some() && path.is_dir() {
                return Err(
                    "Select a file to upload; use @ to reference a target directory".into(),
                );
            }
            let path = std::path::absolute(path).map_err(|error| error.to_string())?;
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            let is_image = crate::media::images::is_image(&path);
            if is_image {
                images += 1;
                if images > MAX_IMAGES {
                    return Err(t("A submission accepts at most 20 images").to_owned());
                }
            }
            plan.push(PlannedFile {
                name,
                path,
                read: is_image && self.accepts_images,
            });
        }
        Ok(plan)
    }

    pub fn insert_files(
        &mut self,
        plan: Vec<PlannedFile>,
        images: Vec<Option<crate::media::images::Attached>>,
    ) {
        for (planned, image) in plan.into_iter().zip(images) {
            let content = file_link(&planned.name, &planned.path);
            self.insert_token(
                format!("[{}]", planned.name),
                content,
                image.as_ref().map(crate::media::images::Attached::block),
                Some(planned.path),
                image.as_ref().map(image_details).unwrap_or_default(),
            );
        }
    }

    pub fn attach_image(&mut self, image: crate::media::images::Attached) -> Result<(), String> {
        if self.image_count() >= MAX_IMAGES {
            return Err(t("A submission accepts at most 20 images").to_owned());
        }
        self.insert_token(
            "[Image]".to_owned(),
            String::new(),
            Some(image.block()),
            None,
            image_details(&image),
        );
        Ok(())
    }

    pub(super) fn image_count(&self) -> usize {
        self.tokens
            .iter()
            .filter(|t| {
                matches!(t.block, Some(dim_agent_types::ContentBlock::Image { .. }))
                    || t.target_image.unwrap_or_else(|| {
                        t.file
                            .as_deref()
                            .is_some_and(crate::media::images::is_image)
                    })
            })
            .count()
    }

    pub fn expanded_text(&self) -> String {
        self.joined(|token| &token.content)
    }

    #[cfg(test)]
    pub fn display_text(&self) -> String {
        self.joined(|token| &token.label)
    }

    fn joined(&self, text_of: fn(&Token) -> &str) -> String {
        let text = self.area.text();
        let mut elements: Vec<_> = self.area.elements().to_vec();
        elements.sort_by_key(|e| e.range.start);
        let mut out = String::new();
        let mut at = 0;
        for element in elements {
            if element.range.start < at || element.range.end > text.len() {
                continue;
            }
            out.push_str(&text[at..element.range.start]);
            match self.tokens.iter().find(|t| t.id == element.id) {
                Some(token) => out.push_str(text_of(token)),
                None => out.push_str(&text[element.range.clone()]),
            }
            at = element.range.end;
        }
        out.push_str(&text[at..]);
        out
    }

    fn prune_tokens(&mut self) {
        let live: Vec<ElementId> = self.area.elements().iter().map(|e| e.id).collect();
        let before = self.tokens.len();
        self.tokens.retain(|t| live.contains(&t.id));
        if self.tokens.len() != before {
            self.renumber();
        }
    }

    fn browse_history(&mut self, up: bool, triggers: bool) -> bool {
        if self.history.is_empty() && (up || self.history_index.is_none()) {
            return false;
        }
        let cursor = self.area.cursor();
        let len = self.area.text().len();
        let single_line = !self.area.text().contains('\n');
        let browsing = self.history_index.is_some();
        if up {
            if cursor != 0 {
                return false;
            }
            if !browsing {
                self.saved_draft = self.area.text().to_owned();
                self.saved_shell = self.shell;
                self.history_index = Some(self.history.len() - 1);
            } else if let Some(index) = self.history_index.filter(|i| *i > 0) {
                self.history_index = Some(index - 1);
            }
            self.load_history(0, triggers);
            return true;
        }
        if !browsing || !(cursor == len || (cursor == 0 && single_line)) {
            return false;
        }
        match self.history_index {
            Some(index) if index + 1 < self.history.len() => {
                self.history_index = Some(index + 1);
                self.load_history(0, triggers);
            }
            _ => {
                self.history_index = None;
                let saved = std::mem::take(&mut self.saved_draft);
                self.shell = self.saved_shell.take();
                self.area.set_text(&saved);
                self.area.set_cursor(saved.len());
                self.tokens.clear();
            }
        }
        true
    }

    fn load_history(&mut self, cursor: usize, triggers: bool) {
        if let Some(entry) = self
            .history_index
            .and_then(|i| self.history.get(i))
            .cloned()
        {
            let (shell, entry) = if triggers {
                Shell::split(&entry)
            } else {
                (None, entry.as_str())
            };
            self.shell = shell;
            self.skill_query_start = None;
            self.area.set_text(entry);
            self.area.set_cursor(cursor.min(entry.len()));
            self.tokens.clear();
        }
    }

    pub fn paste(&mut self, text: &str) {
        let text = sanitize(text);
        if text.is_empty() {
            return;
        }
        self.skill_query_start = None;
        let chars = text.chars().count();
        let lines = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .split('\n')
            .count();
        let (label, content) = if chars > LONG_TEXT_PASTE_MIN_CHARS {
            (
                tf(
                    "[Text: {preview} ({count} chars)]",
                    &[("preview", &preview(&text)), ("count", &chars.to_string())],
                ),
                text.clone(),
            )
        } else if chars >= MULTILINE_PASTE_MIN_CHARS || lines >= MULTILINE_PASTE_MIN_LINES {
            (
                tf("[... {count} lines]", &[("count", &lines.to_string())]),
                text.clone(),
            )
        } else {
            self.area
                .insert_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
            return;
        };
        self.insert_token(label, content, None, None, String::new());
    }

    fn insert_token(
        &mut self,
        buffer: String,
        content: String,
        block: Option<dim_agent_types::ContentBlock>,
        file: Option<std::path::PathBuf>,
        details: String,
    ) {
        let cursor = self.area.cursor();
        let need_leading = {
            let before = &self.area.text()[..cursor];
            !before.is_empty() && !before.ends_with(char::is_whitespace)
        };
        let need_trailing = {
            let after = &self.area.text()[cursor..];
            !after.is_empty() && !after.starts_with(char::is_whitespace)
        };
        if need_leading {
            self.area.insert_str(" ");
        }
        let id = self
            .area
            .insert_element(&buffer, TOKEN_KIND, Some(token_line(&buffer)));
        if need_trailing {
            self.area.insert_str(" ");
        }
        self.tokens.push(Token {
            id,
            label: buffer.clone(),
            buffer,
            content,
            block,
            file,
            target_image: None,
            details,
        });
        self.renumber();
    }

    fn is_image(&self, token: &Token) -> bool {
        if let Some(image) = token.target_image {
            return self.accepts_images && image;
        }
        match (&token.block, &token.file) {
            (Some(block), None) => matches!(block, dim_agent_types::ContentBlock::Image { .. }),
            (Some(_), Some(_)) => self.accepts_images,
            (None, Some(path)) => self.accepts_images && crate::media::images::is_image(path),
            (None, None) => false,
        }
    }

    fn renumber(&mut self) {
        let mut elements: Vec<_> = self.area.elements().to_vec();
        elements.sort_by_key(|element| element.range.start);
        let mut images = 0;
        let mut taken: Vec<String> = Vec::new();
        let mut labels = Vec::with_capacity(self.tokens.len());
        for element in &elements {
            let Some(token) = self.tokens.iter().find(|token| token.id == element.id) else {
                continue;
            };
            let label = if self.is_image(token) {
                images += 1;
                crate::media::images::marker(images, &token.details)
            } else {
                let (stem, close) = match token.buffer.strip_suffix(']') {
                    Some(stem) if token.buffer.starts_with('[') => (stem, "]"),
                    _ => (token.buffer.as_str(), ""),
                };
                let mut label = token.buffer.clone();
                let mut repeat = 2;
                while taken.contains(&label) {
                    label = format!("{stem} #{repeat}{close}");
                    repeat += 1;
                }
                label
            };
            taken.push(label.clone());
            labels.push((element.id, label));
        }
        for (id, label) in labels {
            let Some(token) = self.tokens.iter_mut().find(|token| token.id == id) else {
                continue;
            };
            if token.label == label {
                continue;
            }
            token.label = label.clone();
            self.area.set_element_display(id, Some(token_line(&label)));
        }
    }

    pub fn click(&mut self, cell: Position, area: Rect) {
        if let Some(offset) = self
            .area
            .buffer_pos_at_screen(cell.x, cell.y, area, self.state)
        {
            self.area.clear_selection();
            self.area.set_cursor(offset);
            self.skill_query_start = None;
        }
    }

    pub fn render_rows(
        &mut self,
        text_width: u16,
        max_rows: usize,
        p: &Palette,
    ) -> (Vec<String>, (u16, u16)) {
        let width = text_width.max(1);
        let needed = self.area.desired_height(width).max(1);
        let height = needed.min(max_rows.clamp(1, MAX_INPUT_ROWS) as u16);
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        (&self.area).render_ref(area, &mut buffer, &mut self.state);
        self.highlight_tokens(area, &mut buffer);
        let cursor = self
            .area
            .cursor_pos_with_state(area, self.state)
            .unwrap_or((0, 0));

        let text = crate::ui::theme::ansi::tui_color(&p.text);
        let accent = crate::ui::theme::ansi::tui_color(&p.accent);
        let mut rows = Vec::with_capacity(height as usize);
        for y in 0..height {
            let mut cells: Vec<Cell> = Vec::new();
            let mut x = 0;
            while x < width {
                let cell = &buffer[(x, y)];
                let symbol = cell.symbol().to_owned();
                let w = unicode_width::UnicodeWidthStr::width(symbol.as_str());
                let mut style = Style::default();
                if let Some(color) = text {
                    style = style.fg(color);
                }
                if cell.modifier.contains(Modifier::BOLD) {
                    style = style.add_modifier(Modifier::BOLD);
                    if let Some(color) = accent {
                        style = style.fg(color);
                    }
                }
                if w > 0 {
                    cells.push((symbol, style, w, None));
                }
                x += w.max(1) as u16;
            }
            while cells.last().is_some_and(|c| c.0 == " ") {
                cells.pop();
            }
            rows.push(cells_to_ansi(&cells, &[]));
        }
        if let Some(argument) = self.argument_hint() {
            rows[0].push_str(&crate::ui::theme::ansi::fg(
                &format!(" {argument}"),
                &p.muted,
            ));
        }
        (rows, cursor)
    }

    fn highlight_tokens(&self, area: Rect, buffer: &mut Buffer) {
        for token in dim_agent_types::skill_token::tokens(self.area.text()) {
            for span in self
                .area
                .screen_spans_of_range(token.start..token.end, area, self.state)
            {
                for x in span.x..span.x.saturating_add(span.width) {
                    if let Some(cell) = buffer.cell_mut((x, span.y)) {
                        cell.modifier.insert(Modifier::BOLD);
                    }
                }
            }
        }
    }

    fn argument_hint(&self) -> Option<&'static str> {
        if !self.command_entry() {
            return None;
        }
        let name = self.area.text().strip_prefix('/')?.strip_suffix(' ')?;
        crate::ui::commands::COMMANDS
            .iter()
            .find(|c| c.slash && c.name == name)?
            .argument
    }

    pub fn palette_overlay(
        &mut self,
        width: usize,
        max_rows: usize,
        p: &Palette,
    ) -> Option<crate::ui::render::Overlay> {
        let query = self.palette_query()?.to_owned();
        self.palette.set_query(&query);
        let rows = self.palette_rows();
        Some(palette::render_overlay(
            &self.palette,
            &rows,
            width,
            max_rows,
            p,
        ))
    }

    pub fn palette_panel(
        &mut self,
        width: usize,
        max_rows: usize,
        p: &Palette,
    ) -> Option<Vec<String>> {
        let query = self.palette_query()?.to_owned();
        self.palette.set_query(&query);
        let rows = self.palette_rows();
        Some(palette::render(&self.palette, &rows, width, max_rows, p))
    }
}

fn sanitize(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect()
}

fn preview(text: &str) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned: String = collapsed
        .chars()
        .filter(|c| *c != '[' && *c != ']')
        .collect();
    let cleaned = cleaned.trim().to_owned();
    let head: String = cleaned.chars().take(32).collect();
    if head.is_empty() {
        return t("pasted text").to_owned();
    }
    if collapsed.trim().chars().count() > head.chars().count() {
        format!("{head}...")
    } else {
        head
    }
}

#[derive(Clone)]
pub struct PlannedFile {
    pub name: String,
    pub path: std::path::PathBuf,
    pub read: bool,
}

pub fn read_planned(
    plan: &[PlannedFile],
) -> Result<Vec<Option<crate::media::images::Attached>>, String> {
    let mut images = Vec::with_capacity(plan.len());
    for planned in plan {
        if !planned.read {
            images.push(None);
            continue;
        }
        let image = match crate::media::images::file(&planned.path)
            .map_err(|error| format!("{}: {error}", planned.name))?
        {
            crate::media::images::Item::Image(image) => Some(image),
            crate::media::images::Item::Text(_) => None,
        };
        images.push(image);
    }
    Ok(images)
}

fn image_details(image: &crate::media::images::Attached) -> String {
    let mut details = String::new();
    if image.resized() {
        details.push_str(" · ");
        details.push_str(&image.sizes());
    }
    if let Some(types) = image.media_types() {
        details.push_str(" · ");
        details.push_str(&types);
    }
    if image.animated {
        details.push_str(" · ");
        details.push_str(t("first frame"));
    }
    if image.reencoded() {
        details.push_str(" · ");
        details.push_str(t("re-encoded"));
    }
    details
}

fn token_line(text: &str) -> Line<'static> {
    Line::from(Span::styled(
        text.to_owned(),
        Style::default().add_modifier(Modifier::BOLD),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::{Appearance, ColorMode, Theme};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, Modifiers::NONE)
    }

    fn attach(c: &mut Composer, paths: &[std::path::PathBuf]) -> Result<(), String> {
        let plan = c.plan_files(paths)?;
        let images = read_planned(&plan)?;
        c.insert_files(plan, images);
        Ok(())
    }

    fn typed(c: &mut Composer, text: &str) {
        for ch in text.chars() {
            c.handle_key(key(KeyCode::Char(ch)));
        }
    }

    fn bitmap() -> crate::media::images::Attached {
        crate::media::images::from_pixels(image::DynamicImage::new_rgb8(12, 8)).unwrap()
    }

    fn animated_gif() -> Vec<u8> {
        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            encoder
                .encode_frames([
                    image::Frame::new(image::RgbaImage::from_pixel(
                        2,
                        2,
                        image::Rgba([255, 0, 0, 255]),
                    )),
                    image::Frame::new(image::RgbaImage::from_pixel(
                        2,
                        2,
                        image::Rgba([0, 0, 255, 255]),
                    )),
                ])
                .unwrap();
        }
        gif
    }

    #[test]
    fn restore_at_lays_out_a_message_as_restore_does() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("shot.png");
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&image, png.into_inner()).unwrap();

        let mut source = Composer::new(Vec::new());
        typed(&mut source, "see");
        attach(&mut source, &[image]).unwrap();
        typed(&mut source, " here");
        let Outcome::SubmitDraft { parts, .. } = source.handle_key(key(KeyCode::Enter)) else {
            panic!("expected a draft");
        };
        let message = || dim_agent_types::UserInput {
            content: parts
                .iter()
                .map(|part| match part {
                    DraftPart::File { .. } => panic!("local image was not materialized"),
                    DraftPart::Text(text) => {
                        dim_agent_types::ContentBlock::Text { text: text.clone() }
                    }
                    DraftPart::Block(block) => block.clone(),
                    DraftPart::Paste(text) => {
                        dim_agent_types::ContentBlock::Text { text: text.clone() }
                    }
                })
                .collect(),
        };

        let mut appended = Composer::new(Vec::new());
        appended.restore(message());
        let mut inserted = Composer::new(Vec::new());
        inserted.restore_at(0, message());

        assert_eq!(
            inserted.text(),
            "see [Image] here",
            "the image stays inline, as restore keeps it"
        );
        assert_eq!(
            inserted.text(),
            appended.text(),
            "a send-now recall reads as an Esc recall does"
        );
        let of = |c: &Composer| {
            c.tokens
                .iter()
                .map(|t| (t.label.clone(), t.block.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            of(&inserted),
            of(&appended),
            "both paths give the same image tokens"
        );
        assert!(!of(&inserted).is_empty(), "the image is a token");

        let attachment = dim_agent_types::ContentBlock::Attachment {
            text: "[notes.txt](/files/notes.txt)".into(),
            file_id: "stored-id".into(),
            name: "notes.txt".into(),
            media_type: None,
            bytes: 12,
        };
        let message = dim_agent_types::UserInput {
            content: vec![attachment.clone()],
        };
        let mut appended = Composer::new(Vec::new());
        appended.restore(message.clone());
        let mut inserted = Composer::new(Vec::new());
        inserted.restore_at(0, message);
        let mut retried = Composer::new(Vec::new());
        retried.restore_draft(vec![DraftPart::Block(attachment.clone())]);
        for mut composer in [appended, inserted, retried] {
            composer.accepts_images = false;
            let Outcome::SubmitDraft { text, parts, .. } = composer.submit() else {
                panic!("a restored file must submit its original attachment");
            };
            assert_eq!(text, "[notes.txt](/files/notes.txt)");
            assert_eq!(parts, vec![DraftPart::Block(attachment.clone())]);
        }
    }

    fn transcript(parts: &[DraftPart]) -> String {
        let content: Vec<serde_json::Value> = parts
            .iter()
            .map(|part| match part {
                DraftPart::File { .. } => panic!("expected a prepared transcript"),
                DraftPart::Text(text) | DraftPart::Paste(text) => {
                    serde_json::json!({"type": "text", "text": text})
                }
                DraftPart::Block(block) => serde_json::to_value(block).unwrap(),
            })
            .collect();
        let input = serde_json::json!({
            "id": "input", "sequence": 1, "create_at": 1,
            "type": "input", "name": "message",
            "data": {"user": {"content": content}, "mode": "queue"},
        });
        let applied = serde_json::json!({
            "id": "applied", "sequence": 2, "create_at": 2,
            "type": "input", "name": "applied",
            "data": {"input_id": "input"},
        });
        let mut projection = crate::projection::Projection::default();
        projection.apply("main", &serde_json::from_value(input).unwrap());
        projection.apply("main", &serde_json::from_value(applied).unwrap());
        let row = &projection.snapshot().rows[0];
        row.display.clone().unwrap_or_else(|| row.text.clone())
    }

    fn markers(text: &str) -> Vec<String> {
        text.match_indices("[Image #")
            .map(|(start, _)| {
                let rest = &text[start + "[Image #".len()..];
                let digits = rest
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(rest.len());
                format!("[Image #{}]", &rest[..digits])
            })
            .collect()
    }

    #[test]
    fn enter_submits_and_shift_enter_adds_a_line() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "hello");
        c.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::SHIFT));
        typed(&mut c, "world");
        assert_eq!(c.text(), "hello\nworld");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Submit("hello\nworld".into())
        );
        assert!(c.is_empty());
    }

    #[test]
    fn empty_enter_does_nothing() {
        let mut c = Composer::new(Vec::new());
        assert_eq!(c.handle_key(key(KeyCode::Enter)), Outcome::Handled);
    }

    #[test]
    fn long_pastes_become_one_atomic_token_that_submits_as_a_paste_part() {
        let mut c = Composer::new(Vec::new());
        let block = (1..=12)
            .map(|n| format!("pasted line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        c.paste(&block);
        assert_eq!(c.text(), "[... 12 lines]");
        let mut again = Composer::new(Vec::new());
        again.paste(&block);
        again.handle_key(key(KeyCode::Backspace));
        assert_eq!(again.text(), "");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::SubmitDraft {
                text: block.clone(),
                files: vec![],
                parts: vec![DraftPart::Paste(block)],
            }
        );
        let mut short = Composer::new(Vec::new());
        short.paste("one\ntwo\nthree");
        assert_eq!(
            short.handle_key(key(KeyCode::Enter)),
            Outcome::Submit("one\ntwo\nthree".into())
        );
    }

    #[test]
    fn a_quoted_message_joins_the_draft_and_submits_with_it() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../../../../web/src/features/chat/quote-cases.json"
        ))
        .unwrap();
        for case in cases {
            let field = |name: &str| case[name].as_str().unwrap().to_owned();
            let (draft, result) = (field("draft"), field("result"));
            let mut c = Composer::new(Vec::new());
            c.set_draft(&draft);
            assert_eq!(
                c.quote(&field("message")),
                draft != result,
                "{}",
                field("name")
            );
            assert_eq!(c.text(), result, "{}", field("name"));
            assert_eq!(
                c.handle_key(key(KeyCode::Enter)),
                if result.trim().is_empty() {
                    Outcome::Handled
                } else {
                    Outcome::Submit(result.clone())
                },
                "{}",
                field("name")
            );
        }
        let mut c = Composer::new(Vec::new());
        let block = (1..=12)
            .map(|n| format!("pasted line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        c.paste(&block);
        c.quote("earlier");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::SubmitDraft {
                text: format!("{block}\n\n> earlier\n\n"),
                files: vec![],
                parts: vec![
                    DraftPart::Paste(block),
                    DraftPart::Text("\n\n> earlier\n\n".into()),
                ],
            }
        );
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "!ls");
        assert!(!c.quote("earlier"));
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Shell {
                command: "ls".into(),
                shell: Shell::Recorded,
            }
        );
    }

    #[test]
    fn editing_a_copied_file_does_not_convert_an_identical_typed_link() {
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join("notes.txt");
        std::fs::write(&note, "plain").unwrap();
        let link = format!("[notes.txt]({})", note.display());
        let mut c = Composer::new(Vec::new());
        typed(&mut c, &format!("  文 {link} then "));
        attach(&mut c, &[note]).unwrap();
        let Outcome::SubmitDraft { parts, files, .. } = c.submit() else {
            panic!("expected a file draft");
        };
        let input = crate::model::session::submission::prepared_user(&parts);
        c.insert_message(input, &files);
        assert_eq!(c.display_text(), format!("文 {link} then [notes.txt]"));
        c.handle_key(key(KeyCode::Backspace));
        typed(&mut c, "edited");
        assert_eq!(
            c.submit(),
            Outcome::Submit(format!("文 {link} then edited"))
        );
    }

    #[test]
    fn files_and_long_pastes_submit_as_ordered_parts() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("shot.png");
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&image, png.into_inner()).unwrap();
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, "plain").unwrap();
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "see");
        attach(&mut c, &[image.clone(), notes.clone()]).unwrap();
        let long = "one\ntwo\nthree\nfour".to_owned();
        c.paste(&long);
        assert!(
            c.text()
                .starts_with("see [shot.png] [notes.txt] [... 4 lines]"),
            "{}",
            c.text()
        );
        let Outcome::SubmitDraft { parts, .. } = c.handle_key(key(KeyCode::Enter)) else {
            panic!("expected a draft");
        };
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], DraftPart::Text("see ".into()));
        assert!(matches!(
            &parts[1],
            DraftPart::Block(dim_agent_types::ContentBlock::Image { source }) if source.media_type == "image/png"
        ));
        assert_eq!(
            parts[2],
            DraftPart::Text(format!(" [notes.txt]({}) ", notes.display()))
        );
        assert_eq!(parts[3], DraftPart::Paste(long));
        let mut c = Composer::new(Vec::new());
        let many = vec![image; 21];
        assert!(attach(&mut c, &many).is_err());
        assert_eq!(c.text(), "");
    }

    fn png(path: &std::path::Path) {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(path, png.into_inner()).unwrap();
    }

    fn wide_png(path: &std::path::Path, width: u32) {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(width, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(path, png.into_inner()).unwrap();
    }

    fn noise_rgb(width: u32, height: u32) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut step = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 3);
        for _ in 0..width as usize * height as usize {
            let (red, green, blue) = (step(), step(), step());
            pixels.extend([(red >> 24) as u8, (green >> 24) as u8, (blue >> 24) as u8]);
        }
        pixels
    }

    fn noise_png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::ImageEncoder::write_image(
            image::codecs::png::PngEncoder::new(&mut bytes),
            &noise_rgb(width, height),
            width,
            height,
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
        bytes
    }

    fn noise_jpeg(width: u32, height: u32, quality: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality);
        encoder
            .encode(
                &noise_rgb(width, height),
                width,
                height,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        bytes
    }

    fn oriented_jpeg(width: u32, height: u32, orientation: u16) -> Vec<u8> {
        let mut bytes = noise_jpeg(width, height, 90);
        let mut exif = vec![0xFF, 0xE1, 0x00, 0x22];
        exif.extend(b"Exif\0\0");
        exif.extend(b"II\x2A\x00");
        exif.extend(8u32.to_le_bytes());
        exif.extend(1u16.to_le_bytes());
        exif.extend(0x0112u16.to_le_bytes());
        exif.extend(3u16.to_le_bytes());
        exif.extend(1u32.to_le_bytes());
        exif.extend(orientation.to_le_bytes());
        exif.extend([0, 0]);
        exif.extend(0u32.to_le_bytes());
        bytes.splice(2..2, exif);
        bytes
    }

    #[test]
    fn images_follow_what_the_model_accepts() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("shot.png");
        png(&image);
        let mut c = Composer::new(Vec::new());
        c.set_accepts_images(false);
        attach(&mut c, std::slice::from_ref(&image)).unwrap();
        attach(&mut c, std::slice::from_ref(&image)).unwrap();
        assert_eq!(c.display_text(), "[shot.png] [shot.png #2]");
        let link = format!("[shot.png]({})", image.display());
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::SubmitDraft {
                text: format!("{link} {link}"),
                parts: vec![DraftPart::Text(format!("{link} {link}"))],
                files: [0, link.len() + 1]
                    .map(|byte_offset| SentFile {
                        block: 0,
                        byte_offset,
                        link: link.clone(),
                        path: image.clone(),
                    })
                    .into(),
            }
        );
        let image = crate::media::images::from_bytes(std::fs::read(&image).unwrap()).unwrap();
        c.attach_image(image).unwrap();
        assert_eq!(c.display_text(), "[Image #1]");
        assert!(matches!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Rejected(reason) if reason.contains("[Image #1]")
        ));
        assert_eq!(c.display_text(), "[Image #1]");
        c.set_accepts_images(true);
        assert!(matches!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::SubmitDraft { parts, .. } if matches!(parts[..], [DraftPart::Block(_)])
        ));
    }

    #[test]
    fn a_path_attached_to_an_image_model_keeps_its_scaled_block_and_sizes() {
        use dim_agent_capabilities::file_storage::images::MAX_EDGE;
        let width = MAX_EDGE * 2;
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("wide.png");
        wide_png(&image, width);
        let mut c = Composer::new(Vec::new());
        attach(&mut c, std::slice::from_ref(&image)).unwrap();
        assert_eq!(
            c.display_text(),
            format!("[Image #1 · {width}×2 → {MAX_EDGE}×1]")
        );
        c.set_accepts_images(false);
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Submit(format!("[wide.png]({})", image.display()))
        );
        let mut c = Composer::new(Vec::new());
        attach(&mut c, std::slice::from_ref(&image)).unwrap();
        let Outcome::SubmitDraft { parts, .. } = c.handle_key(key(KeyCode::Enter)) else {
            panic!("expected a draft")
        };
        assert!(matches!(
            &parts[..],
            [DraftPart::Block(dim_agent_types::ContentBlock::Image { source })]
                if source.media_type == "image/png"
        ));
    }

    #[test]
    fn an_animated_image_says_its_first_frame_is_sent() {
        let image = crate::media::images::from_bytes(animated_gif()).unwrap();
        assert!(image.animated && image.scaled && !image.resized());
        let mut c = Composer::new(Vec::new());
        c.attach_image(image).unwrap();
        assert_eq!(
            c.display_text(),
            "[Image #1 · image/gif → image/jpeg · first frame]"
        );
    }

    #[test]
    fn a_reencoded_image_shows_both_media_types_in_its_marker() {
        let image = crate::media::images::from_bytes(noise_png(1500, 1500)).unwrap();
        assert!(image.scaled && !image.resized());
        let mut c = Composer::new(Vec::new());
        c.attach_image(image).unwrap();
        assert_eq!(c.display_text(), "[Image #1 · image/png → image/jpeg]");
    }

    #[test]
    fn an_exif_rotation_reencoded_at_the_same_size_says_reencoded() {
        for orientation in [3, 6] {
            let image =
                crate::media::images::from_bytes(oriented_jpeg(40, 20, orientation)).unwrap();
            assert!(
                image.scaled && !image.resized() && image.media_types().is_none(),
                "orientation {orientation}"
            );
            let mut c = Composer::new(Vec::new());
            c.attach_image(image).unwrap();
            assert_eq!(c.display_text(), "[Image #1 · re-encoded]");
        }
    }

    #[test]
    fn a_jpeg_that_fits_only_after_the_reencode_says_reencoded() {
        use dim_agent_capabilities::file_storage::images::{MAX_BASE64_BYTES, base64_len};
        let bytes = noise_jpeg(1500, 1500, 100);
        assert!(
            base64_len(bytes.len() as u64) > MAX_BASE64_BYTES,
            "{}",
            bytes.len()
        );
        let image = crate::media::images::from_bytes(bytes).unwrap();
        assert!(image.scaled && !image.resized() && image.media_types().is_none());
        let mut c = Composer::new(Vec::new());
        c.attach_image(image).unwrap();
        assert_eq!(c.display_text(), "[Image #1 · re-encoded]");
    }

    #[test]
    fn a_clipboard_image_shows_both_sizes_in_its_marker() {
        use dim_agent_capabilities::file_storage::images::MAX_EDGE;
        let width = MAX_EDGE * 2;
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("wide.png");
        wide_png(&image, width);
        let image = crate::media::images::from_bytes(std::fs::read(&image).unwrap()).unwrap();
        let mut c = Composer::new(Vec::new());
        c.attach_image(image).unwrap();
        assert_eq!(
            c.display_text(),
            format!("[Image #1 · {width}×2 → {MAX_EDGE}×1]")
        );
        assert!(matches!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::SubmitDraft { parts, .. } if matches!(parts[..], [DraftPart::Block(_)])
        ));
    }

    #[test]
    fn a_small_clipboard_bitmap_keeps_its_plain_marker() {
        let image =
            crate::media::images::from_pixels(image::DynamicImage::new_rgb8(12, 8)).unwrap();
        assert!(image.scaled && !image.resized());
        let mut c = Composer::new(Vec::new());
        c.attach_image(image).unwrap();
        assert_eq!(c.display_text(), "[Image #1]");
    }

    #[test]
    fn an_image_above_the_pixel_guard_is_refused_and_leaves_the_draft_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("huge.gif");
        let mut gif = b"GIF89a".to_vec();
        gif.extend(12000u16.to_le_bytes());
        gif.extend(9000u16.to_le_bytes());
        gif.extend([0, 0, 0, 0]);
        gif.push(b';');
        std::fs::write(&image, gif).unwrap();
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "look");
        let error = attach(&mut c, std::slice::from_ref(&image)).unwrap_err();
        assert!(error.contains("12000×9000"), "{error}");
        assert_eq!(c.text(), "look");
    }

    #[test]
    fn an_inline_branch_keeps_a_draft_holding_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("shot.png");
        png(&image);
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/branch look at ");
        let image = crate::media::images::from_bytes(std::fs::read(&image).unwrap()).unwrap();
        c.attach_image(image).unwrap();
        assert!(matches!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Rejected(reason) if reason.contains("[Image #1]")
        ));
        assert_eq!(c.display_text(), "/branch look at [Image #1]");
    }

    #[test]
    fn a_draft_and_its_message_show_the_same_image_markers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.png");
        png(&path);
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "这是什么？");
        let entries =
            crate::media::attachments::pasted_entries(path.to_str().unwrap(), dir.path()).unwrap();
        attach(&mut c, &entries).unwrap();
        c.attach_image(crate::media::images::from_bytes(std::fs::read(&path).unwrap()).unwrap())
            .unwrap();
        let draft = c.display_text();
        assert_eq!(draft, "这是什么？ [Image #1] [Image #2]");
        let Outcome::SubmitDraft { parts, .. } = c.handle_key(key(KeyCode::Enter)) else {
            panic!("expected the two images to submit as blocks")
        };
        let row = transcript(&parts);
        assert_eq!(markers(&row), ["[Image #1]", "[Image #2]"]);
        assert_eq!(markers(&draft), markers(&row));
    }

    #[test]
    fn a_mentioned_image_shows_the_image_marker() {
        let dir = tempfile::tempdir().unwrap();
        png(&dir.path().join("shot.png"));
        let mut c = Composer::new(Vec::new());
        c.set_root(dir.path().to_owned());
        typed(&mut c, "look at @sh");
        assert_eq!(picked(&mut c, "sh"), ["shot.png"]);
        c.handle_key(key(KeyCode::Enter));
        assert_eq!(c.display_text(), "look at [Image #1] ");
        let Outcome::SubmitDraft { parts, .. } = c.handle_key(key(KeyCode::Enter)) else {
            panic!("expected the mentioned image to submit as a block")
        };
        assert!(matches!(parts[1], DraftPart::Block(_)));
        assert_eq!(parts[0], DraftPart::Text("look at ".into()));
    }

    #[test]
    fn images_renumber_when_one_is_removed() {
        let mut c = Composer::new(Vec::new());
        c.attach_image(bitmap()).unwrap();
        c.attach_image(bitmap()).unwrap();
        assert_eq!(c.display_text(), "[Image #1] [Image #2]");
        c.handle_key(key(KeyCode::Home));
        c.handle_key(key(KeyCode::Delete));
        assert_eq!(c.display_text(), " [Image #1]");
        c.handle_key(key(KeyCode::End));
        c.attach_image(bitmap()).unwrap();
        assert_eq!(c.display_text(), " [Image #1] [Image #2]");
        assert!(!c.display_text().contains("#2 #2"));
    }

    #[test]
    fn the_image_marker_is_not_translated() {
        let previous = crate::ui::i18n::active();
        crate::ui::i18n::set(crate::ui::i18n::Locale::ZhCn);
        let mut c = Composer::new(Vec::new());
        c.attach_image(crate::media::images::from_bytes(animated_gif()).unwrap())
            .unwrap();
        let draft = c.display_text();
        assert!(draft.starts_with("[Image #1"), "{draft}");
        assert!(draft.contains("仅首帧"), "{draft}");
        let Outcome::SubmitDraft { parts, .. } = c.handle_key(key(KeyCode::Enter)) else {
            panic!("expected a draft")
        };
        let row = transcript(&parts);
        crate::ui::i18n::set(previous);
        assert_eq!(row, "[Image #1]");
    }

    #[test]
    fn an_image_marker_never_enters_the_input_history() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "look");
        c.attach_image(bitmap()).unwrap();
        let Outcome::SubmitDraft { text, parts, .. } = c.handle_key(key(KeyCode::Enter)) else {
            panic!("expected a draft")
        };
        assert!(matches!(
            &parts[..],
            [DraftPart::Text(_), DraftPart::Block(_)]
        ));
        let text = text.trim().to_owned();
        assert_eq!(text, "look");
        c.push_history(&text);
        c.handle_key(key(KeyCode::Up));
        assert_eq!(c.text(), "look");
        assert!(!c.display_text().contains("[Image"));
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Submit("look".into())
        );
    }

    #[test]
    fn an_image_only_send_leaves_the_first_up_working() {
        let mut c = Composer::new(vec!["previous".into()]);
        c.attach_image(bitmap()).unwrap();
        let Outcome::SubmitDraft { text, .. } = c.handle_key(key(KeyCode::Enter)) else {
            panic!("expected the image to submit as a draft")
        };
        assert_eq!(text, "");
        c.push_history(text.trim());
        c.handle_key(key(KeyCode::Up));
        assert_eq!(c.text(), "previous");
    }

    #[test]
    fn a_shell_draft_holding_only_an_image_does_nothing() {
        let mut c = Composer::new(vec!["!ls".into()]);
        typed(&mut c, "!");
        c.attach_image(bitmap()).unwrap();
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Handled,
            "an empty shell command is neither run nor recorded"
        );
        assert_eq!(c.shell(), Some(Shell::Recorded));
        assert_eq!(c.display_text(), "[Image #1]");
        c.handle_key(key(KeyCode::Home));
        c.handle_key(key(KeyCode::Up));
        assert_eq!(
            c.text(),
            "ls",
            "the first Up recalls the previous command, not an empty one"
        );
    }

    #[test]
    fn a_dropped_directory_is_one_token_sent_as_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("my docs");
        std::fs::create_dir(&docs).unwrap();
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "look at");
        attach(&mut c, std::slice::from_ref(&docs)).unwrap();
        assert_eq!(c.text(), "look at [my docs]");
        c.handle_key(key(KeyCode::Backspace));
        assert_eq!(c.text(), "look at ");
        attach(&mut c, std::slice::from_ref(&docs)).unwrap();
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Submit(format!("look at [my docs](<{}>)", docs.display()))
        );
    }

    fn picked(c: &mut Composer, query: &str) -> Vec<String> {
        let started = std::time::Instant::now();
        loop {
            let found: Vec<String> = c
                .mention_candidates(query)
                .into_iter()
                .map(|candidate| candidate.text)
                .collect();
            if !c.mention_searching() || started.elapsed() > std::time::Duration::from_secs(10) {
                return found;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn at_mentions_pick_files_as_tokens_and_open_directories() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "").unwrap();
        let mut c = Composer::new(Vec::new());
        c.set_root(dir.path().to_owned());
        typed(&mut c, "read @no");
        assert!(c.mention_open());
        assert_eq!(picked(&mut c, "no"), ["notes.txt"]);
        c.handle_key(key(KeyCode::Enter));
        assert_eq!(c.text(), "read @notes.txt ");
        assert!(!c.mention_open());
        typed(&mut c, "@sr");
        assert_eq!(picked(&mut c, "sr")[0], "src/");
        c.handle_key(key(KeyCode::Tab));
        assert_eq!(c.text(), "read @notes.txt @src/");
        assert_eq!(picked(&mut c, "src/"), ["src/main.rs"]);
        c.handle_key(key(KeyCode::Enter));
        assert_eq!(c.text(), "read @notes.txt @src/main.rs ");
        typed(&mut c, "@x");
        c.handle_key(key(KeyCode::Esc));
        assert!(!c.mention_open());
        assert_eq!(c.text(), "read @notes.txt @src/main.rs @x");
        let notes = dir.path().join("notes.txt");
        let main = dir.path().join("src").join("main.rs");
        let first = format!("[@notes.txt]({})", notes.display());
        let second = format!("[@src/main.rs]({})", main.display());
        let text = format!("read {first} {second} @x");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::SubmitDraft {
                text: text.clone(),
                parts: vec![DraftPart::Text(text)],
                files: vec![
                    SentFile {
                        block: 0,
                        byte_offset: 5,
                        link: first.clone(),
                        path: notes
                    },
                    SentFile {
                        block: 0,
                        byte_offset: 6 + first.len(),
                        link: second,
                        path: main
                    },
                ],
            }
        );
        typed(&mut c, "!ls @s");
        assert!(!c.mention_open());
    }

    #[test]
    fn tab_accepts_an_at_mention_and_never_sends() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "").unwrap();
        let mut c = Composer::new(Vec::new());
        c.set_root(dir.path().to_owned());
        typed(&mut c, "read @no");
        assert_eq!(picked(&mut c, "no"), ["notes.txt"]);
        assert_eq!(c.handle_key(key(KeyCode::Tab)), Outcome::Handled);
        assert_eq!(c.text(), "read @notes.txt ");
        assert!(!c.mention_open());
    }

    #[test]
    fn short_pastes_are_inserted_verbatim_and_labels_stay_unique() {
        let mut c = Composer::new(Vec::new());
        c.paste("short\ntext");
        assert_eq!(c.text(), "short\ntext");
        c.clear();
        let block = "a\nb\nc\nd\ne";
        c.paste(block);
        c.paste(block);
        assert_eq!(c.display_text(), "[... 5 lines] [... 5 lines #2]");
    }

    #[test]
    fn history_walks_back_and_returns_the_saved_draft() {
        let mut c = Composer::new(vec!["first".into(), "second".into()]);
        typed(&mut c, "draft");
        c.handle_key(key(KeyCode::Up));
        assert_eq!(c.text(), "draft");
        c.handle_key(key(KeyCode::Up));
        assert_eq!(c.text(), "second");
        c.handle_key(key(KeyCode::Up));
        assert_eq!(c.text(), "first");
        c.handle_key(key(KeyCode::Down));
        assert_eq!(c.text(), "second");
        c.handle_key(key(KeyCode::Down));
        assert_eq!(c.text(), "draft");
    }

    #[test]
    fn a_multi_line_draft_walks_history_from_its_start_and_comes_back() {
        let mut c = Composer::new(vec!["one\ntwo".into(), "last".into()]);
        typed(&mut c, "top");
        c.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::SHIFT));
        typed(&mut c, "bottom");
        c.handle_key(key(KeyCode::Up));
        c.handle_key(key(KeyCode::Up));
        assert_eq!(c.text(), "top\nbottom");
        c.handle_key(key(KeyCode::Up));
        assert_eq!(c.text(), "last");
        c.handle_key(key(KeyCode::Up));
        assert_eq!(c.text(), "one\ntwo");
        c.handle_key(key(KeyCode::Down));
        assert_eq!(c.text(), "one\ntwo");
        c.handle_key(key(KeyCode::Down));
        c.handle_key(key(KeyCode::Down));
        assert_eq!(c.text(), "last");
        c.handle_key(key(KeyCode::Down));
        assert_eq!(c.text(), "top\nbottom");
    }

    #[test]
    fn removed_suspend_submits_as_text_and_ctrl_z_stays_undo() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/suspend");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Submit("/suspend".into())
        );
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "draft");
        c.handle_key(KeyEvent::new(KeyCode::Char('z'), Modifiers::CTRL));
        assert_ne!(c.text(), "draft", "ctrl+z undid the typing");
    }

    #[test]
    fn slash_opens_the_palette_and_enter_runs_the_selected_command() {
        for (query, name) in [("/", "new"), ("/e", "effort")] {
            let mut c = Composer::new(Vec::new());
            typed(&mut c, query);
            assert!(c.palette_open());
            assert_eq!(
                c.handle_key(key(KeyCode::Enter)),
                Outcome::Command {
                    name: name.into(),
                    args: String::new()
                }
            );
            assert!(c.is_empty());
        }

        for draft in ["keys", "keys "] {
            let mut c = Composer::new(Vec::new());
            typed(&mut c, draft);
            c.handle_key(key(KeyCode::Home));
            typed(&mut c, "/");
            assert!(!c.palette_open());
            c.handle_key(key(KeyCode::Esc));
            assert_eq!(c.text(), format!("/{draft}"));
            assert!(matches!(
                c.handle_key(key(KeyCode::Enter)),
                Outcome::Submit(text) if text == format!("/{draft}")
            ));
        }
    }

    #[test]
    fn ctrl_p_and_ctrl_n_step_the_palette_without_closing_it() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/");
        let rows = c.palette_rows();
        assert!(rows.len() > 2, "the palette lists several commands");
        let start = c.palette.current(&rows);
        let ctrl = |code| KeyEvent::new(code, Modifiers::CTRL);
        c.handle_key(ctrl(KeyCode::Char('n')));
        assert!(c.palette_open());
        assert_eq!(c.text(), "/", "Ctrl+N does not type into the query");
        assert!(c.palette.current(&rows) > start, "Ctrl+N moves down");
        c.handle_key(ctrl(KeyCode::Char('p')));
        assert!(c.palette_open());
        assert_eq!(c.text(), "/", "Ctrl+P does not type into the query");
        assert_eq!(c.palette.current(&rows), start, "Ctrl+P moves back up");
    }

    #[test]
    fn palette_requires_an_exact_exit_before_dispatch() {
        for query in ["/exi", "/qui"] {
            let mut c = Composer::new(Vec::new());
            typed(&mut c, query);
            assert_eq!(c.handle_key(key(KeyCode::Enter)), Outcome::Handled);
            assert_eq!(c.text(), "/exit");
        }
        for query in ["/exit", "/quit"] {
            let mut c = Composer::new(Vec::new());
            typed(&mut c, query);
            assert_eq!(
                c.handle_key(key(KeyCode::Enter)),
                Outcome::Command {
                    name: "exit".into(),
                    args: String::new()
                }
            );
        }
    }

    #[test]
    fn enter_dispatches_an_exactly_typed_unavailable_command() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/compact");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "compact".into(),
                args: String::new()
            }
        );
    }

    #[test]
    fn enter_dispatches_a_hidden_command_prefix_ahead_of_fuzzy_rows() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/comp");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "compact".into(),
                args: String::new()
            }
        );
    }

    #[test]
    fn enter_resolves_a_hidden_command_prefix_instead_of_submitting_it() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/ren");
        assert_eq!(c.handle_key(key(KeyCode::Enter)), Outcome::Handled);
        assert_eq!(c.text(), "/rename ");
        assert!(!c.palette_open());
    }

    #[test]
    fn enter_keeps_the_navigated_row_after_a_partial_query() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/comp");
        c.handle_key(key(KeyCode::Down));
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "tools".into(),
                args: String::new()
            }
        );
    }

    #[test]
    fn enter_runs_the_highlighted_row_after_navigation_returns_to_the_top() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/comp");
        c.handle_key(key(KeyCode::Down));
        c.handle_key(key(KeyCode::Up));
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "devices".into(),
                args: String::new()
            }
        );
    }

    #[test]
    fn enter_folds_the_query_case() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/L");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "login".into(),
                args: String::new()
            }
        );
    }

    #[test]
    fn enter_runs_a_description_match_in_one_enter() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/computer");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "devices".into(),
                args: String::new()
            }
        );
    }

    #[test]
    fn enter_after_an_unrendered_edit_beats_a_matching_skill() {
        let mut c = Composer::new(Vec::new());
        c.set_skills(vec![palette::Skill {
            name: "compact-notes".into(),
            description: "Writes compact notes".into(),
            display_name: None,
            display_description: None,
        }]);
        typed(&mut c, "/compac");
        c.handle_key(key(KeyCode::Down));
        typed(&mut c, "t");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "compact".into(),
                args: String::new()
            }
        );
    }

    #[test]
    fn enter_fills_an_exactly_typed_unavailable_argument_command() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/rename");
        assert_eq!(c.handle_key(key(KeyCode::Enter)), Outcome::Handled);
        assert_eq!(c.text(), "/rename ");
        assert!(!c.palette_open());
    }

    #[test]
    fn navigation_that_moves_nothing_keeps_the_hidden_resolution() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/ren");
        c.handle_key(key(KeyCode::Down));
        assert_eq!(c.handle_key(key(KeyCode::Enter)), Outcome::Handled);
        assert_eq!(c.text(), "/rename ");

        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/compact");
        c.handle_key(key(KeyCode::Down));
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "compact".into(),
                args: String::new()
            }
        );
    }

    #[test]
    fn a_command_that_declares_an_argument_fills_the_prompt_instead_of_running() {
        for code in [KeyCode::Enter, KeyCode::Tab] {
            let mut c = Composer::new(Vec::new());
            c.set_context(crate::ui::commands::Context {
                session: true,
                ..crate::ui::commands::Context::default()
            });
            typed(&mut c, "/ren");
            assert_eq!(c.handle_key(key(code)), Outcome::Handled);
            assert_eq!(c.text(), "/rename ", "the palette waits for the title");
            assert!(!c.palette_open());
        }
    }

    #[test]
    fn tab_completes_each_row_kind_without_running_it() {
        for (query, filled) in [
            ("/", "/new"),
            ("/ke", "/keys"),
            ("/ren", "/rename "),
            ("/exi", "/exit"),
            ("/ex", "/export"),
        ] {
            let mut c = Composer::new(Vec::new());
            c.set_context(crate::ui::commands::Context {
                session: true,
                ..crate::ui::commands::Context::default()
            });
            typed(&mut c, query);
            assert_eq!(c.handle_key(key(KeyCode::Tab)), Outcome::Handled, "{query}");
            assert_eq!(c.text(), filled, "{query}");
        }

        let mut c = Composer::new(Vec::new());
        c.set_skills(vec![palette::Skill {
            name: "commit".into(),
            description: "Writes commit messages".into(),
            display_name: None,
            display_description: None,
        }]);
        typed(&mut c, "/comm");
        assert_eq!(c.handle_key(key(KeyCode::Tab)), Outcome::Handled);
        assert_eq!(c.text(), "/skill:commit ");
        assert!(!c.palette_open());

        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/zzz");
        assert_eq!(c.handle_key(key(KeyCode::Tab)), Outcome::Handled);
        assert_eq!(c.text(), "/zzz", "a row that does not exist fills nothing");
    }

    #[test]
    fn repeated_tab_never_dispatches_the_completed_command() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/");
        for _ in 0..3 {
            assert_eq!(c.handle_key(key(KeyCode::Tab)), Outcome::Handled);
            assert_eq!(c.text(), "/new");
        }
    }

    #[test]
    fn enter_still_runs_a_command_without_an_argument() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/ke");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "keys".into(),
                args: String::new(),
            }
        );
        assert!(c.is_empty());
    }

    #[test]
    fn a_skill_row_completes_without_sending_and_preserves_newline_keys() {
        for event in [
            key(KeyCode::Enter),
            key(KeyCode::Tab),
            KeyEvent::new(KeyCode::Enter, Modifiers::SHIFT),
            KeyEvent::new(KeyCode::Enter, Modifiers::ALT),
        ] {
            let mut c = Composer::new(Vec::new());
            c.set_skills(vec![palette::Skill {
                name: "commit".into(),
                description: "Writes commit messages".into(),
                display_name: None,
                display_description: None,
            }]);
            typed(&mut c, "/comm");
            assert!(!c.submits(&event));
            let result = c.handle_key(event);
            if event.mods != Modifiers::NONE {
                assert_eq!(result, Outcome::Handled);
                assert_eq!(c.text(), "/comm\n");
            } else {
                assert_eq!(result, Outcome::Handled);
                assert_eq!(c.text(), "/skill:commit ");
            }
            assert!(!c.palette_open());
        }
    }

    #[test]
    fn hidden_exact_approval_is_dispatched_before_palette_prefix_matches() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/approval");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "permissions".into(),
                args: String::new(),
            }
        );
        assert!(c.is_empty());
    }

    #[test]
    fn escape_clears_the_query_then_closes_the_palette() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/hist");
        c.handle_key(key(KeyCode::Esc));
        assert_eq!(c.text(), "/");
        assert!(c.palette_open());
        c.handle_key(key(KeyCode::Esc));
        assert!(c.is_empty());
        assert!(!c.palette_open());
    }

    #[test]
    fn typed_commands_with_arguments_are_commands() {
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/resume abc123");
        assert!(!c.palette_open(), "a space ends the command name");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "resume".into(),
                args: "abc123".into()
            }
        );
        typed(&mut c, "/compact focus on verification");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Command {
                name: "compact".into(),
                args: "focus on verification".into()
            }
        );
        typed(&mut c, "/etc/hosts is odd");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Submit("/etc/hosts is odd".into())
        );
    }

    #[test]
    fn bangs_on_an_empty_draft_switch_to_shell_mode() {
        let mut c = Composer::new(vec!["!!git log".into(), "plain".into()]);
        typed(&mut c, "!!!");
        assert_eq!(c.shell(), Some(Shell::Private));
        assert_eq!(c.text(), "!", "a third bang is text");
        c.handle_key(key(KeyCode::Backspace));
        c.handle_key(key(KeyCode::Backspace));
        assert_eq!(c.shell(), Some(Shell::Recorded));
        typed(&mut c, "/ls -a");
        assert!(!c.palette_open(), "shell mode has no palette");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Shell {
                command: "/ls -a".into(),
                shell: Shell::Recorded
            }
        );
        assert_eq!(c.shell(), None, "a run leaves shell mode");

        typed(&mut c, "hi!");
        assert_eq!((c.shell(), c.text()), (None, "hi!"));
        c.clear();

        typed(&mut c, "!");
        c.handle_key(key(KeyCode::Up));
        assert_eq!((c.shell(), c.text()), (None, "plain"));
        c.handle_key(key(KeyCode::Up));
        assert_eq!((c.shell(), c.text()), (Some(Shell::Private), "git log"));
        c.handle_key(key(KeyCode::Down));
        c.handle_key(key(KeyCode::Down));
        assert_eq!((c.shell(), c.text()), (Some(Shell::Recorded), ""));
    }

    #[test]
    fn rows_scroll_after_seven_and_the_cursor_stays_visible() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let mut c = Composer::new(Vec::new());
        for n in 0..10 {
            typed(&mut c, &format!("line {n}"));
            c.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::SHIFT));
        }
        let (rows, cursor) = c.render_rows(40, MAX_INPUT_ROWS, &theme.palette);
        assert_eq!(rows.len(), MAX_INPUT_ROWS);
        assert!((cursor.1 as usize) < rows.len());

        for (ending, column) in [("ZZ", 19), ("界", 18)] {
            let final_line = format!("BND{}{}", "Z".repeat(15), ending);
            let draft = format!("{}{final_line}", "0123456789\n".repeat(9));
            c.set_draft(&draft);
            let (rows, cursor) = c.render_rows(21, MAX_INPUT_ROWS, &theme.palette);
            assert_eq!(cursor, (0, MAX_INPUT_ROWS as u16 - 1));
            assert!(drawn_token(&rows).0.contains(&final_line));
            c.handle_key(key(KeyCode::Backspace));
            let (_, cursor) = c.render_rows(21, MAX_INPUT_ROWS, &theme.palette);
            assert_eq!(cursor, (column, MAX_INPUT_ROWS as u16 - 1));
            assert_eq!(
                c.text(),
                &draft[..draft.len() - ending.chars().last().unwrap().len_utf8()]
            );
        }
    }

    #[test]
    fn a_filled_skill_draws_and_submits_the_same_token() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let palette = theme.palette;

        let mut c = Composer::new(Vec::new());
        c.set_skills(vec![palette::Skill {
            name: "status".into(),
            description: "Show the status".into(),
            display_name: None,
            display_description: None,
        }]);
        typed(&mut c, "/stat");
        assert_eq!(c.handle_key(key(KeyCode::Tab)), Outcome::Handled);

        let (rows, cursor) = c.render_rows(60, MAX_INPUT_ROWS, &palette);
        let (drawn, bold) = drawn_token(&rows);
        assert_eq!(drawn.trim_end(), "/skill:status", "{rows:?}");
        assert_eq!(
            bold, "/skill:status",
            "the whole reference is one unit: {rows:?}"
        );
        assert_eq!(
            cursor,
            (14, 0),
            "the cursor sits after the reference and space"
        );

        assert_eq!(
            c.text(),
            "/skill:status ",
            "the draft's text is still the canonical token"
        );
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Submit("/skill:status ".into()),
            "the message carries the token, not the drawn name"
        );
    }

    #[test]
    fn a_typed_token_draws_as_typed() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let mut c = Composer::new(Vec::new());
        typed(&mut c, "/skill:status and /skill:commit");
        let (rows, _) = c.render_rows(60, MAX_INPUT_ROWS, &theme.palette);
        let (drawn, bold) = drawn_token(&rows);
        assert_eq!(drawn.trim_end(), "/skill:status and /skill:commit");
        assert_eq!(bold, "/skill:status/skill:commit");
    }

    #[test]
    fn a_skill_named_like_a_command_keeps_its_token() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let mut c = Composer::new(Vec::new());
        c.set_skills(vec![palette::Skill {
            name: "models".into(),
            description: "List the models".into(),
            display_name: None,
            display_description: None,
        }]);
        typed(&mut c, "/skill:mode");
        assert_eq!(c.handle_key(key(KeyCode::Tab)), Outcome::Handled);
        let (rows, _) = c.render_rows(60, MAX_INPUT_ROWS, &theme.palette);
        let (drawn, _) = drawn_token(&rows);
        assert_eq!(
            drawn.trim_end(),
            "/skill:models",
            "the plain name would read as the command, so the token stays"
        );
        assert_eq!(c.text(), "/skill:models ");
        assert_eq!(
            c.handle_key(key(KeyCode::Enter)),
            Outcome::Submit("/skill:models ".into()),
            "a message, never the `/models` command"
        );
    }

    #[test]
    fn a_filled_skill_deletes_as_one_token() {
        let mut c = Composer::new(Vec::new());
        c.set_skills(vec![palette::Skill {
            name: "status".into(),
            description: "Show the status".into(),
            display_name: None,
            display_description: None,
        }]);
        typed(&mut c, "/stat");
        assert_eq!(c.handle_key(key(KeyCode::Tab)), Outcome::Handled);
        typed(&mut c, "hi");
        assert_eq!(c.text(), "/skill:status hi");

        c.handle_key(key(KeyCode::Backspace));
        c.handle_key(key(KeyCode::Backspace));
        assert_eq!(c.text(), "/skill:status ");
        c.handle_key(key(KeyCode::Backspace));
        assert_eq!(c.text(), "/skill:status", "the space after the token goes");
        c.handle_key(key(KeyCode::Backspace));
        assert_eq!(c.text(), "", "the reference goes as one unit");
    }

    #[test]
    fn a_filled_skill_wraps_without_losing_its_prefix() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let mut c = Composer::new(Vec::new());
        c.set_skills(vec![palette::Skill {
            name: "status".into(),
            description: "Show the status".into(),
            display_name: None,
            display_description: None,
        }]);
        typed(&mut c, "/stat");
        assert_eq!(c.handle_key(key(KeyCode::Tab)), Outcome::Handled);
        let (rows, _) = c.render_rows(8, MAX_INPUT_ROWS, &theme.palette);
        let (drawn, bold) = drawn_token(&rows);
        assert_eq!(
            drawn.lines().collect::<String>(),
            "/skill:status",
            "{rows:?}"
        );
        assert_eq!(bold, "/skill:status", "{rows:?}");
    }

    fn drawn_token(rows: &[String]) -> (String, String) {
        let mut visible = String::new();
        let mut bold = String::new();
        for row in rows {
            let mut marked = false;
            let mut chars = row.chars();
            while let Some(c) = chars.next() {
                if c == '\x1b' {
                    let mut codes = String::new();
                    for c in chars.by_ref() {
                        if c == 'm' {
                            break;
                        }
                        codes.push(c);
                    }
                    marked = codes.split(['[', ';']).any(|code| code == "1");
                    continue;
                }
                visible.push(c);
                if marked {
                    bold.push(c);
                }
            }
            visible.push('\n');
        }
        (visible, bold)
    }
}
