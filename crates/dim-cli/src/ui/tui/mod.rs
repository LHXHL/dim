use super::device_panel::DevicePanel;
use super::remote_access;
use crate::commands::devices::{Devices, Target};
use dim_agent_types::ROOT_BRANCH_ID;
use ratatui::layout::Rect;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::commands::management::{self, editor};
use crate::media::clipboard::message::{Message as CopiedMessage, revision as clipboard_revision};
use crate::model::session::submission::{Delivery, PreparedDraft, SubmissionKey};
use crate::model::session::{
    Area, Command, CompactReply, CompactionSetting, ContextReading, DIM_OAUTH_ID, DeleteOutcome,
    DeleteReply, DraftPart, ManagementAction, ManagementRefusal, ManagementRequest,
    ManagementResult, Origin, PromptField, PromptSetting, RenameReply, SessionEnvs, SessionPort,
    SubmitMode, SuggestionSetting, SwitchKind, Update,
};
#[cfg(test)]
use crate::model::shell::Outcome as ShellOutcome;
use crate::model::shell::ShellRun;
use crate::model::view::{
    CompactionState, Earlier, LineState, LineView, LoopCount, RowKind, SideLine, TaskKind,
    TaskOutcome, TaskTarget, ViewRow, ViewSnapshot,
};
use crate::ui::Env;
use crate::ui::Initial;
use crate::ui::approvals_panel::{ApprovalsPanel, CommandBoundary, preset_label};
use crate::ui::commands::{COMMANDS, Context as CommandContext, Needs};
use crate::ui::composer::{
    Composer, Outcome as ComposerOutcome, SavedDraft, Shell, history, is_branch_command_text,
};
use crate::ui::env_panel::EnvPanel;
use crate::ui::i18n::{self, t, tf};
use crate::ui::language_panel::LanguagePanel;
use crate::ui::lines_panel::{LinesPanel, short_id};
use crate::ui::list_panel::{Event as ListEvent, Item, ListPanel};
use crate::ui::management_panel::ManagementPanel;
use crate::ui::models_panel::ModelsPanel;
use crate::ui::oauth_view::OauthView;
use crate::ui::plugins_panel::PluginsPanel;
use crate::ui::progress::ProgressBar;
use crate::ui::prompts::{
    AskUserPrompt, Effect, EffortPrompt, ExitConfirm, ExitReason, PermissionPrompt, WriteTarget,
};
use crate::ui::providers_panel::ProvidersPanel;
use crate::ui::queue_panel::QueuePanel;
use crate::ui::render::fullscreen::{BlockRows, Document, Layout, MouseOutcome, ToolOffsets};
use crate::ui::render::markdown::FenceMachine;
use crate::ui::render::markdown::{MarkdownRenderer, OpenFenceRows};
use crate::ui::render::panel::{clip, wrap, wrap_words};
use crate::ui::render::screen::ActivityChip;
use crate::ui::render::{Frame, FullScreen, Overlay, Screen};
use crate::ui::report_panel;
use crate::ui::runtime_panel::RuntimePanel;
use crate::ui::sessions_panel::SessionsPanel;
use crate::ui::settings_panel::{Setting, SettingsPanel, Values as SettingValues};
use crate::ui::status::{Reporter, Runs, Status};
use crate::ui::tasks_panel::TasksPanel;
use crate::ui::terminal::{
    InputEvent, KeyCode, KeyEvent, Modifiers, Terminal, TerminalError, Wait,
};
use crate::ui::text::{
    RUNNING_MARK, STATUS_MARK, display_width, truncate_cells, truncate_cells_start,
};
use crate::ui::theme::ansi::{Paint, fg, paint};
use crate::ui::theme::{Palette, Theme, detect};
use crate::ui::theme_panel::ThemePanel;
use crate::ui::timeline_panel::{TimelineAction, TimelinePanel};
use crate::ui::title::WindowTitle;
use crate::ui::transcript::block::{Block, Tone, group_rows, opens_group, plan_links, project_row};
use crate::ui::transcript::blocks::{
    SHELL_PREVIEW_LINES, boundary_line, gutter_text, live_thinking, render_block, render_shell,
    thinking_body_rows, thinking_elapsed_rows, thinking_open_rows, thinking_tail_rows, width_of,
};
#[cfg(test)]
use crate::ui::transcript::blocks::{THINKING_ROWS, settled_thinking};
use crate::ui::transcript::commit::CommitState;
use crate::ui::transcript::reveal::Reveal;
use crate::ui::transcript::stream::{StreamPlanner, TextBlock, render_open};
use crate::ui::transcript::tool_group::{
    Detail, State as GroupState, ToolGroup, card_actions, group_id, lay_out_group,
    project_fullscreen_group, project_group, render_group,
};
use crate::ui::update_drafts::{
    DraftSnapshot, LineDraftSnapshot, LineField, LineTitleSnapshot, PaletteLineStashSnapshot,
    UpdateDrafts,
};
use crate::ui::upgrade_dialog::{Blocked, UpgradeDialog};
use crate::wire::Configuration;
use crate::wire::usage::format_tokens;

mod commands;
mod drafts;
mod effects;
mod input;
mod render;
mod terminal_loop;
#[cfg(test)]
mod tests;
mod thought_stream;
mod updates;
use drafts::*;
use render::*;
use terminal_loop::*;
use thought_stream::*;

const COMPOSER_PLACEHOLDER: &str = "Ask anything... · Ctrl+J newline";
const SHELL_PLACEHOLDER: &str = "Run a shell command · Esc to exit";
const TOOL_DETAILS_KEY: &str = "tuiToolDetails";
const LEGACY_TOOL_DETAILS_KEY: &str = "tuiToolDetailsExpanded";
const THINKING_DETAILS_KEY: &str = "tuiThinkingDetailsExpanded";
const DEFAULT_SEND_MODE_KEY: &str = "tuiDefaultSendMode";
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(100);
const RESIZE_MAX_DELAY: Duration = Duration::from_millis(500);
const HISTORY_MAX_BLOCKS: usize = 5_000;
const REWRITE_MAX_ROWS: usize = 10_000;
const REWRITE_LOG_CAPACITY: usize = 64;

struct LandingTarget {
    row_id: String,
    pick: bool,
}
const FRAME_INTERVAL: Duration = Duration::from_nanos(1_000_000_000_u64.div_ceil(240));
const SESSION_POLL: Duration = Duration::from_millis(40);
const GIT_BRANCH_POLL: Duration = Duration::from_secs(10);
const MARGIN: usize = 1;
const EXIT_ARM: Duration = Duration::from_millis(2500);
enum Placement {
    New,
    Stream,
    Continue,
    Thought {
        id: String,
        finished: bool,
        written: usize,
        committed_end: Option<usize>,
    },
}

const MOUSE_KEY: &str = "tuiMouseMode";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Jump {
    Top,
    Bottom,
    Pick,
    Block(usize),
    Before(usize),
    ShowTall(usize),
}

const LOAD_MORE: &str = "\u{1}load-more";

fn apply_jump(full: &mut FullScreen, app: &App, jump: Jump) {
    match jump {
        Jump::Bottom => full.follow(),
        Jump::Top => full.scroll_to_top(),
        Jump::Pick => full.focus_older(app),
        Jump::Block(id) => full.pick_block(id, app),
        Jump::Before(id) => full.show_before_block(id, app),
        Jump::ShowTall(id) => full.show_tall_block(id, app),
    }
}

const NOTICE_TTL: Duration = Duration::from_millis(2500);
const PULSE: Duration = Duration::from_millis(250);
const PULSE_FRAMES: [&str; 4] = ["·", "•", "●", "•"];
const TASK_PULSE: Duration = Duration::from_millis(120);
const TASK_PULSE_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn is_interactive() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

pub struct UpdateRequest {
    pub fullscreen: bool,
    pub session_id: Option<String>,
    pub draft: Option<UpdateDrafts>,
}

pub fn run(
    host: Box<dyn SessionPort>,
    surroundings: Env,
    update: tokio::sync::oneshot::Sender<UpdateRequest>,
    devices: Devices,
    target: Arc<Target>,
) -> i32 {
    let code = run_terminal(host, surroundings, update, devices, target);
    history::flush();
    code
}

pub struct WebOpened<'a> {
    pub url: &'a str,
    pub sign_in: Option<&'a str>,
    pub session_id: Option<&'a str>,
}

pub fn print_web_panel(opened: &WebOpened) {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        println!("Web workspace  {}", opened.url);
        match opened.sign_in {
            Some(url) => println!("Open this link to sign in: {url}"),
            None => println!("Opened in your browser."),
        }
        println!("Press Ctrl+C to stop the Web workspace.");
        return;
    }
    let palette = Theme::detect(&detect::env_from_process(), true, None)
        .1
        .palette;
    let cols = crate::ui::terminal::window_size().map_or(80, |(cols, _)| usize::from(cols));
    print!("{}", web_panel(cols, &palette, opened));
    if let Some(url) = opened.sign_in {
        println!("\n {}\n {url}\n", t("Sign-in link:"));
    }
}

fn write_notifications(
    notifications: &mut Vec<crate::ui::notify::Event>,
    terminal: &crate::ui::notify::Terminal,
    mut write: impl FnMut(&[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for event in std::mem::take(notifications) {
        write(&crate::ui::notify::sequence(terminal, &event))?;
    }
    Ok(())
}

struct App {
    devices: Option<Devices>,
    target: Option<Arc<Target>>,
    local_return: Option<(String, Option<String>)>,
    preparing_draft: Option<PreparingDraft>,
    deliveries: HashMap<(String, String, String), PendingDelivery>,
    retained_uploads: HashMap<(String, String, String), Vec<DraftPart>>,
    host: Box<dyn SessionPort>,
    composer: Composer,
    cwd_key: String,
    history_key: String,
    workspace: String,
    home: PathBuf,
    tool_detail: Detail,
    thinking_detail: Detail,
    expand_all: Option<Detail>,
    thinking_choices: HashMap<(String, String), HashMap<String, bool>>,
    thinking_gesture: u64,
    default_send_mode: SubmitMode,
    tool_choices: HashMap<(String, String), HashMap<String, bool>>,
    tool_gesture: u64,
    tail_groups: Vec<(usize, ToolGroup, ToolOffsets)>,
    tail_thoughts: Vec<(std::ops::Range<usize>, String)>,
    notices: Vec<String>,
    expired_dim_plan_url: Option<String>,
    reports: Vec<Block>,
    report_error: Option<crate::projection::report::Captured>,
    report_sequence: u64,
    banner_committed: bool,
    snapshot: Option<ViewSnapshot>,
    label: Option<ModelLabel>,
    failure: Option<String>,
    failure_resumable: bool,
    failure_at_startup: bool,
    failure_resume: Option<String>,
    invocation: String,
    program: String,
    reconnecting: bool,
    exit_code: Option<i32>,
    failure_committed: bool,
    planner: StreamPlanner,
    thoughts: HashMap<String, ThoughtStream>,
    excerpts: HashMap<(String, String, String), DisplayedExcerpt>,
    thinking_reveal_delay: Duration,
    commits: CommitState,
    stream_seed: u64,
    markdown: MarkdownRenderer,
    palette: Palette,
    prompt: Option<Prompt>,
    question_stash: Option<AskUserPrompt>,
    answered: HashSet<(String, String)>,
    notice: Option<(String, Instant)>,
    exit_armed_until: Option<Instant>,
    run_started: Option<Instant>,
    last_pulse: u64,
    task_pulse: (Instant, usize),
    queue_rows: usize,
    side_rows: usize,
    history: std::collections::VecDeque<Block>,
    member_history: std::collections::VecDeque<Block>,
    member_choices: HashMap<String, bool>,
    member_expansions: HashMap<String, bool>,
    member_rewrites: u64,
    result_blocks: HashMap<usize, String>,
    dropped: usize,
    stream_block: Option<usize>,
    rewrites: u64,
    rewrite_log: std::collections::VecDeque<usize>,
    card_blocks: Vec<usize>,
    message_blocks: Vec<usize>,
    card_second: u64,
    session_id: String,
    initial: Option<Initial>,
    unsent: Option<Initial>,
    permission_policy: Option<dim_agent_types::PermissionPolicy>,
    tool_mode: String,
    tool_mode_effective: String,
    tool_mode_available: Vec<String>,
    environments_supported: bool,
    session_envs: Option<SessionEnvs>,
    context: Option<ContextReading>,
    login_attempts: u64,
    theme_context: Option<ThemeContext>,
    reflow_requested: bool,
    window_floor: usize,
    history_floor: usize,
    load_more: bool,
    reveal_pending: bool,
    landing: Option<LandingTarget>,
    startup_session: Option<String>,
    awaiting_window: bool,
    switches: PendingSwitches,
    pending_boundary: Option<SwitchKind>,
    pending_line: Option<String>,
    window_messages: usize,
    history_request: Option<(usize, usize)>,
    fullscreen: bool,
    signed_in: bool,
    account_issuer: Option<String>,
    service_tiers: bool,
    jump: Option<Jump>,
    settings_return: Option<Setting>,
    remote_login_return: bool,
    permissions_return: Option<ApprovalsPanel>,
    models_return: Option<ModelsPanel>,
    pub mouse: bool,
    notify: bool,
    revealed: std::collections::HashMap<String, (Reveal, usize)>,
    pub notifications: Vec<crate::ui::notify::Event>,
    notified_request: Option<String>,
    notified_tasks: HashSet<String>,
    runs: Runs,
    palette_stash: Option<SavedDraft>,
    palette_line_stash: Option<(Option<LineDraft>, LineTitleDraft)>,
    palette_return: Option<(String, usize)>,
    pending_menu_return: Option<(String, usize)>,
    branch: Option<String>,
    git_head: Option<PathBuf>,
    git_checked: Instant,
    shell: Option<crate::ui::shell::Running>,
    send_now: Option<SendNow>,
    unsent_send_now: VecDeque<SavedDraft>,
    clipboard: Option<ClipboardRead>,
    copying: Option<tokio::sync::oneshot::Receiver<CopiedMessage>>,
    copied: Option<CopiedMessage>,
    sent_files: HashMap<String, Vec<crate::media::attachments::SentFile>>,
    image_read: Option<ImageRead>,
    terminal_clipboard: bool,
    clipboard_reads: u64,
    terminal_requests: Vec<TerminalRequest>,
    shell_runs: Vec<ShellRun>,
    output_target: Option<(u64, TaskTarget)>,
    member_target: Option<(u64, String, TaskTarget)>,
    compaction_targets: Option<(
        u64,
        std::collections::BTreeSet<crate::model::view::CompactionTarget>,
    )>,
    upgrade: Option<UpgradeDialog>,
    daemon_can_drain: bool,
    update_requested: bool,
    line_draft: Option<LineDraft>,
    line_title: LineTitleDraft,
    fork_draft: Option<String>,
    startup_draft: Option<UpdateDrafts>,
    management_edits: Vec<ManagementDraft>,
    management_named: Option<(Area, ManagementAction, Option<String>)>,
    suggestion: Option<Suggestion>,
    suggestion_setting: Option<SuggestionSetting>,
    suggestion_methods: bool,
    command_boundary: CommandBoundary,
    suggestion_flip: bool,
    compaction_setting: Option<CompactionSetting>,
    #[cfg(test)]
    banner_version: Option<&'static str>,
    compaction_adopted: Option<crate::wire::Configuration>,
    prompt_setting: Option<PromptSetting>,
    prompt_draft: Option<(PromptField, editor::Draft)>,
    pending_prompt: Option<PendingPrompt>,
    next_prompt_request: u64,
}

impl App {
    #[cfg(test)]
    fn new(
        host: Box<dyn SessionPort>,
        markdown: MarkdownRenderer,
        palette: Palette,
        home: PathBuf,
        cwd_key: String,
    ) -> Self {
        let mut app = Self::at_target(None, host, markdown, palette, home, cwd_key);
        app.thinking_reveal_delay = Duration::ZERO;
        app
    }

    fn at_target(
        target: Option<Arc<Target>>,
        host: Box<dyn SessionPort>,
        markdown: MarkdownRenderer,
        palette: Palette,
        home: PathBuf,
        cwd_key: String,
    ) -> Self {
        let remote = target.as_ref().filter(|target| target.address.is_some());
        let remote_name = remote.map(|target| target.name.clone());
        let history_key = remote.map_or_else(
            || cwd_key.clone(),
            |target| format!("{}:{cwd_key}", target.id),
        );
        let past = history::load(&home, &history_key);
        let mouse = crate::ui::config::read(&home, MOUSE_KEY).is_none_or(|v| v != "off");
        let notify = crate::ui::config::read(&home, crate::ui::notify::NOTIFY_KEY)
            .is_none_or(|v| v != false);
        let mut composer = Composer::new(past);
        if let Some(target) = remote {
            composer.set_remote(target.clone(), cwd_key.clone());
        } else {
            composer.set_root(PathBuf::from(&cwd_key));
        }
        let tool_mode =
            crate::client::configure::saved_tool_mode(&home).unwrap_or_else(|| "normal".into());
        let mut app = Self {
            devices: None,
            target,
            history_key,
            local_return: None,
            preparing_draft: None,
            deliveries: HashMap::new(),
            retained_uploads: HashMap::new(),
            host,
            composer,
            workspace: String::new(),
            cwd_key,
            tool_detail: saved_tool_detail(&home),
            thinking_detail: saved_detail(&home, THINKING_DETAILS_KEY),
            expand_all: None,
            thinking_choices: HashMap::new(),
            thinking_gesture: 0,
            default_send_mode: if crate::ui::config::read(&home, DEFAULT_SEND_MODE_KEY)
                .is_some_and(|value| value == SubmitMode::Queue.as_str())
            {
                SubmitMode::Queue
            } else {
                SubmitMode::Steer
            },
            tool_choices: HashMap::new(),
            tool_gesture: 0,
            tail_groups: Vec::new(),
            tail_thoughts: Vec::new(),
            home,
            notices: Vec::new(),
            expired_dim_plan_url: None,
            reports: Vec::new(),
            report_error: None,
            report_sequence: 0,
            banner_committed: false,
            snapshot: None,
            label: None,
            failure: None,
            failure_resumable: true,
            failure_at_startup: false,
            failure_resume: None,
            invocation: String::new(),
            program: String::new(),
            reconnecting: false,
            exit_code: None,
            failure_committed: false,
            planner: StreamPlanner::new(),
            thoughts: HashMap::new(),
            excerpts: HashMap::new(),
            thinking_reveal_delay: THINKING_REVEAL_DELAY,
            commits: CommitState::default(),
            stream_seed: 0,
            markdown,
            palette,
            prompt: None,
            question_stash: None,
            answered: HashSet::new(),
            notice: None,
            exit_armed_until: None,
            run_started: None,
            queue_rows: 0,
            side_rows: 0,
            last_pulse: 0,
            task_pulse: (Instant::now(), 0),
            history: Default::default(),
            member_history: Default::default(),
            member_choices: HashMap::new(),
            member_expansions: HashMap::new(),
            member_rewrites: 0,
            result_blocks: HashMap::new(),
            dropped: 0,
            stream_block: None,
            rewrites: 0,
            rewrite_log: Default::default(),
            card_blocks: Vec::new(),
            message_blocks: Vec::new(),
            card_second: 0,
            session_id: String::new(),
            initial: None,
            unsent: None,
            send_now: None,
            unsent_send_now: VecDeque::new(),
            tool_mode: tool_mode.clone(),
            tool_mode_effective: tool_mode,
            tool_mode_available: Vec::new(),
            environments_supported: false,
            session_envs: None,
            permission_policy: Some(dim_agent_types::PermissionPolicy {
                preset: dim_agent_types::PermissionPreset::WorkspaceWrite,
                ..Default::default()
            }),
            context: None,
            login_attempts: 0,
            theme_context: None,
            reflow_requested: false,
            window_floor: 0,
            history_floor: 0,
            load_more: false,
            reveal_pending: false,
            landing: None,
            startup_session: None,
            awaiting_window: false,
            switches: PendingSwitches::default(),
            pending_boundary: None,
            pending_line: None,
            window_messages: 0,
            history_request: None,
            fullscreen: false,
            signed_in: false,
            account_issuer: None,
            service_tiers: false,
            jump: None,
            settings_return: None,
            remote_login_return: false,
            permissions_return: None,
            models_return: None,
            mouse,
            notify,
            notifications: Vec::new(),
            revealed: std::collections::HashMap::new(),
            notified_request: None,
            notified_tasks: HashSet::new(),
            runs: Runs::default(),
            palette_stash: None,
            palette_line_stash: None,
            palette_return: None,
            pending_menu_return: None,
            branch: None,
            git_head: None,
            git_checked: Instant::now(),
            shell: None,
            clipboard: None,
            copying: None,
            copied: None,
            sent_files: HashMap::new(),
            image_read: None,
            terminal_clipboard: false,
            clipboard_reads: 0,
            terminal_requests: Vec::new(),
            shell_runs: Vec::new(),
            output_target: None,
            member_target: None,
            compaction_targets: None,
            upgrade: None,
            daemon_can_drain: false,
            update_requested: false,
            line_draft: None,
            line_title: LineTitleDraft::new(),
            fork_draft: None,
            startup_draft: None,
            management_edits: Vec::new(),
            management_named: None,
            suggestion: None,
            suggestion_setting: None,
            suggestion_methods: false,
            command_boundary: CommandBoundary::on(remote_name),
            suggestion_flip: false,
            compaction_setting: None,
            #[cfg(test)]
            banner_version: None,
            compaction_adopted: None,
            prompt_setting: None,
            prompt_draft: None,
            pending_prompt: None,
            next_prompt_request: 0,
        };
        app.show_workspace(None);
        app
    }

    fn scroll_overlay(&mut self, rows: isize) {
        let code = if rows > 0 { KeyCode::Down } else { KeyCode::Up };
        self.handle(InputEvent::Key(KeyEvent::new(code, Modifiers::NONE)));
    }

    fn pick_overlay(&mut self, row: usize, id: &str) {
        if self.overlay_item(row).as_ref().map(|(_, id)| id.as_str()) != Some(id) {
            return;
        }
        let selected = match &mut self.prompt {
            Some(Prompt::Tasks(panel)) => panel.select_mouse_item(row),
            Some(Prompt::Sessions(panel)) => panel.select_mouse_item(row),
            Some(Prompt::Lines(panel)) => panel.select_mouse_item(row),
            Some(Prompt::Timeline(panel)) => panel.select_mouse_item(row),
            _ => false,
        };
        if selected {
            self.handle(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                Modifiers::NONE,
            )));
        }
    }

    fn paint_theme(&mut self, id: &str) {
        let Some(context) = &mut self.theme_context else {
            return;
        };
        let theme = crate::ui::theme::Theme::named(
            id,
            context.mode,
            context.appearance,
            context.background.as_deref(),
        );
        context.active = id.to_owned();
        self.markdown = MarkdownRenderer::new(&theme);
        self.palette = theme.palette;
        self.reflow_requested = true;
    }

    fn request_reflow(&mut self) {
        self.reflow_requested = true;
    }

    fn shown_tool_detail(&self) -> Detail {
        self.expand_all.unwrap_or(self.tool_detail)
    }

    fn shown_thinking_detail(&self) -> Detail {
        self.expand_all.unwrap_or(self.thinking_detail)
    }

    fn toggle_all_details(&mut self) {
        let expanded = self.shown_tool_detail() == Detail::Expanded
            && self.shown_thinking_detail() == Detail::Expanded;
        let next = if expanded {
            Detail::Collapsed
        } else {
            Detail::Expanded
        };
        self.expand_all = Some(next);
        self.tool_gesture += 1;
        self.thinking_gesture += 1;
        self.tool_choices
            .retain(|(session, _), _| session != &self.session_id);
        self.thinking_choices
            .retain(|(session, _), _| session != &self.session_id);
        self.member_choices.clear();
        self.member_expansions.clear();
        self.refresh_tool_choices();
        for block in &mut self.history {
            match block {
                Block::ToolGroup(group) => group.detail = next,
                Block::Thinking { expanded, .. } => *expanded = next == Detail::Expanded,
                _ => {}
            }
        }
        self.sync_tool_origins();
        self.request_reflow();
    }

    fn take_reflow_request(&mut self) -> bool {
        std::mem::take(&mut self.reflow_requested)
    }

    fn session_active(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.rows.iter().any(|r| r.kind == RowKind::UserMessage))
    }

    fn keyboard_free(&self) -> bool {
        self.prompt.is_none() && !self.composer.palette_open() && !self.composer.mention_open()
    }

    fn native_selection(&self) -> bool {
        match &self.prompt {
            Some(Prompt::Login(view)) => view.native_selection(),
            Some(Prompt::Providers(panel)) => panel.native_selection(),
            _ => false,
        }
    }

    fn command_entry_open(&self) -> bool {
        (self.composer.skill_draft || self.composer.palette_open() || self.composer.command_entry())
            && self.decision_allows_commands()
    }

    fn decision_allows_commands(&self) -> bool {
        matches!(self.prompt, Some(Prompt::Permission(_)))
            || matches!(&self.prompt, Some(Prompt::Ask(prompt)) if !prompt.typing)
    }

    fn command_panel(prompt: &Prompt) -> bool {
        matches!(
            prompt,
            Prompt::Devices(_)
                | Prompt::Sessions(_)
                | Prompt::Tasks(_)
                | Prompt::Lines(_)
                | Prompt::Timeline(_)
                | Prompt::Queue(_)
                | Prompt::Export(_)
                | Prompt::Report(_)
                | Prompt::Fork(_)
                | Prompt::Models(_)
                | Prompt::Providers(_)
                | Prompt::Plugins(_)
                | Prompt::Runtime(_)
                | Prompt::Management(_)
                | Prompt::Login(_)
                | Prompt::Approvals(_)
                | Prompt::Theme(_)
                | Prompt::Language(_)
                | Prompt::Env(_)
                | Prompt::Settings(_)
                | Prompt::RemoteAccess(_)
                | Prompt::AutoReview(_)
                | Prompt::Effort(_)
        )
    }

    fn restore_command_menu(&mut self) {
        if self.has_active_draft() {
            self.palette_return = None;
            return;
        }
        if let Some((query, selected)) = self.palette_return.take() {
            self.composer.restore_palette(&query, selected);
        }
    }

    fn open_devices(&mut self, current_sessions: bool) {
        let (Some(runtime), Some(target)) = (self.devices.clone(), self.target.clone()) else {
            return;
        };
        let current_session_id = (!self.session_id.is_empty()).then(|| self.session_id.clone());
        let reconnect = target
            .address
            .as_ref()
            .map(|_| (self.cwd_key.clone(), current_session_id.clone()));
        let mut panel = DevicePanel::new(
            runtime,
            target,
            current_session_id,
            self.local_return.clone(),
            reconnect,
            self.failure.is_some(),
        );
        if current_sessions {
            panel.current_sessions();
        }
        self.open_prompt(Prompt::Devices(Box::new(panel)));
    }

    fn open_prompt(&mut self, prompt: Prompt) {
        if matches!(self.prompt, Some(Prompt::Sessions(_))) {
            self.host.send(Command::CloseSessions);
        }
        if !matches!(prompt, Prompt::Management(_)) {
            self.models_return = None;
        }
        if let Some(Prompt::Ask(question)) = self.prompt.take() {
            self.question_stash = Some(question);
        }
        self.prompt = Some(prompt);
    }

    fn sync_sessions(&mut self) {
        while let Some(command) = match &mut self.prompt {
            Some(Prompt::Sessions(panel)) => panel.request(),
            _ => None,
        } {
            self.host.send(command);
        }
    }

    fn restore_question(&mut self) {
        if self.prompt.is_some() || self.question_stash.is_none() {
            return;
        }
        let asked = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.questions.first());
        if asked == self.question_stash.as_ref().map(|held| &held.call) {
            self.prompt = self.question_stash.take().map(Prompt::Ask);
        } else {
            self.question_stash = None;
        }
    }

    fn running(&self) -> bool {
        self.failure.is_none()
            && !self.reconnecting
            && self.snapshot.as_ref().is_some_and(|s| s.running)
    }

    fn poll_interval(&self) -> Duration {
        if self.running() || (self.failure.is_none() && self.awaiting_window) {
            FRAME_INTERVAL
        } else {
            SESSION_POLL
        }
    }

    fn insertion_refused(&mut self) -> bool {
        if self.send_now.is_none() {
            return false;
        }
        self.set_notice(t(
            "Send now is stopping the run; paste again when the draft is sent",
        ));
        true
    }

    fn insertion_pending(&self) -> bool {
        self.clipboard.is_some() || self.image_read.is_some()
    }

    fn refuse_while_inserting(&mut self) {
        let notice = if self.clipboard.is_some() {
            t("Wait for clipboard insertion before sending")
        } else {
            t("Wait for the image insertion before sending")
        };
        self.set_notice(notice);
    }

    fn suggestion_wanted(&self) -> bool {
        self.failure.is_none()
            && self.prompt.is_none()
            && self.composer.is_empty()
            && self.snapshot.as_ref().is_none_or(|snapshot| {
                snapshot.questions.is_empty()
                    && snapshot.approvals.is_empty()
                    && snapshot
                        .goal
                        .as_ref()
                        .is_none_or(|goal| goal.status != crate::model::goal::Status::Active)
            })
    }

    fn turn_completed(&mut self, turn_id: &str) {
        if self.suggestion_wanted() {
            self.host.send(Command::Suggest {
                turn_id: turn_id.to_owned(),
            });
        }
    }

    fn accept_suggestion(&mut self) {
        let Some(suggestion) = self.suggestion.take() else {
            return;
        };
        self.set_draft(&suggestion.text);
        self.host.send(Command::SuggestionRespond {
            turn_id: suggestion.turn_id,
            accept: true,
        });
    }

    fn dismiss_suggestion(&mut self) {
        let Some(suggestion) = self.suggestion.take() else {
            return;
        };
        self.host.send(Command::SuggestionRespond {
            turn_id: suggestion.turn_id,
            accept: false,
        });
    }

    fn set_draft(&mut self, text: &str) {
        self.leave_send_now_composer();
        self.dismiss_suggestion();
        self.composer.set_draft(text);
    }

    fn quote_into_composer(&mut self, text: &str) {
        if self.composer.quote(text) {
            self.leave_send_now_composer();
        } else if self.composer.shell().is_some() {
            self.set_notice(t("Leave shell mode to quote a message"));
        }
    }

    fn save_suggestion_flip(&mut self) {
        let Some(setting) = self.suggestion_setting.clone() else {
            return;
        };
        self.host.send(Command::SaveSuggestionSetting {
            expected_revision: setting.revision,
            enabled: !setting.document.enabled,
            max_chars: setting.document.max_chars,
            max_unused: setting.document.max_unused,
        });
    }

    fn context(&self) -> CommandContext {
        CommandContext {
            session: self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| !snapshot.session_id.is_empty()),
            running: self.running(),
            queued: !self.queued().is_empty(),
            fullscreen: self.fullscreen,
            signed_in: self.signed_in,
            service_tiers: self.service_tiers,
        }
    }

    fn steer(&mut self) {
        if let Some(id) = self.queued().into_iter().next() {
            self.host.send(Command::InputControl {
                input_id: id,
                action: "steer",
            });
        }
    }

    fn settling_key_refused(&mut self, key: &KeyEvent) -> bool {
        self.composer.submits(key)
            || key.code == KeyCode::Char('s') && key.mods.contains(Modifiers::CTRL)
    }

    fn submits_in_alternate_mode(&self, key: &KeyEvent) -> bool {
        key.code == KeyCode::Char('s')
            && key.mods.contains(Modifiers::CTRL)
            && self.running()
            && !self.composer.is_empty()
            && self.composer.shell().is_none()
            && !self.composer.palette_open()
            && !self.composer.mention_open()
    }

    fn recall_newest_queued(&mut self) {
        if let Some(id) = self.queued().pop() {
            self.withdraw(id);
        }
    }

    fn recall_all_queued(&mut self) {
        for id in self.queued() {
            self.host.send(Command::InputControl {
                input_id: id,
                action: "withdraw",
            });
        }
    }

    fn attachment_submission_pending(&self, line: &str) -> bool {
        self.preparing_draft.is_some()
            || self
                .deliveries
                .contains_key(&self.upload_scope(&self.session_id, line))
    }

    fn submit_send_now(&mut self, mut pending: SendNow) {
        let outcome = self
            .composer
            .with_saved_draft(&mut pending.draft, Composer::submit);
        if self.attachment_submission_pending(&pending.line)
            && matches!(
                outcome,
                ComposerOutcome::Submit(_) | ComposerOutcome::SubmitDraft { .. }
            )
        {
            if !pending.in_composer {
                self.composer
                    .with_saved_draft(&mut pending.draft, |composer| {
                        Self::restore_outcome_into(composer, outcome);
                    });
                self.keep_send_now_draft(pending.draft);
            }
            self.set_notice(t(
                "The previous attachment submission is pending; draft retained",
            ));
            return;
        }
        if let ComposerOutcome::Rejected(reason) = outcome {
            if !pending.in_composer {
                self.keep_send_now_draft(pending.draft);
            }
            self.set_notice(reason);
            return;
        }
        if pending.in_composer
            && !matches!(outcome, ComposerOutcome::Handled | ComposerOutcome::Pass)
        {
            self.composer.clear();
        }
        self.dispatch_composer(
            outcome,
            SubmitMode::Queue,
            pending.line,
            pending.session,
            ComposerTarget::Message,
        );
        if pending.in_composer {
            self.restore_stashed_draft();
        }
    }

    fn target_session(&self) -> Origin {
        if self.session_id.is_empty() {
            Origin::Home
        } else {
            Origin::Session(self.session_id.clone())
        }
    }

    fn permission_change(&self, change: crate::args::permission::PresetSelection) -> Command {
        Command::SetPermission {
            change,
            session: self.target_session(),
            line: self.default_line(),
        }
    }

    fn target_line(&self) -> String {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.focus.clone())
            .unwrap_or_default()
    }

    fn default_line(&self) -> String {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.default_branch_id.clone())
            .unwrap_or_default()
    }

    fn send_now(&mut self) {
        if let Some(pending) = &self.send_now
            && !pending.submit_cancelled
        {
            self.notice = None;
            return;
        }
        let line = self.target_line();
        let session = self.target_session();
        let draft = self.composer.clone_draft().map(Box::new);
        if let Some(pending) = &mut self.send_now {
            pending.line = line;
            pending.session = session;
            pending.submit_cancelled = false;
            pending.draft_lost = false;
            if !pending.in_composer {
                pending.at = 0;
            }
            pending.draft = draft;
            pending.in_composer = true;
            pending.restore_on_return = false;
            self.notice = None;
            return;
        }
        self.send_now = Some(SendNow {
            line: line.clone(),
            session: session.clone(),
            submit_cancelled: false,
            draft_lost: false,
            at: 0,
            draft,
            in_composer: true,
            restore_on_return: false,
        });
        self.recall_all_queued();
        self.host.send(Command::SubmitNow { line, session });
    }

    fn withdraw(&mut self, id: String) {
        if self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot
                .queued
                .iter()
                .any(|input| input.id == id && !input.recallable)
        }) {
            self.notices.push(
                t("Messages with attachments stay queued; use /queue to steer or delete them")
                    .into(),
            );
            return;
        }
        self.host.send(Command::InputControl {
            input_id: id,
            action: "withdraw",
        });
    }

    fn permission_panels(&mut self) -> impl Iterator<Item = &mut ApprovalsPanel> {
        let shown = match &mut self.prompt {
            Some(Prompt::Approvals(panel)) => Some(panel),
            _ => None,
        };
        shown.into_iter().chain(&mut self.permissions_return)
    }

    fn show_command_boundary(&mut self) {
        let boundary = self.command_boundary.clone();
        for panel in self.permission_panels() {
            panel.set_boundary(boundary.clone());
        }
    }

    fn permissions_panel(&mut self) -> ApprovalsPanel {
        self.host.send(Command::ReadIsolation);
        ApprovalsPanel::new(
            self.permission_policy.as_ref(),
            self.command_boundary.clone(),
        )
    }

    fn show_permission_unknown(&mut self) {
        if let Some(Prompt::Approvals(panel)) = &mut self.prompt {
            panel.set_policy(None);
        }
        self.permission_policy = None;
        if let Some(Prompt::Settings(panel)) = &self.prompt {
            self.open_settings(panel.selected());
        }
    }

    fn set_notice(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now() + NOTICE_TTL));
    }

    fn arm_exit(&mut self) {
        self.exit_armed_until = Some(Instant::now() + EXIT_ARM);
    }

    fn busy_reason(&self) -> Option<ExitReason> {
        let snapshot = self.snapshot.as_ref()?;
        if !snapshot.questions.is_empty() {
            return Some(ExitReason::AskUserPending);
        }
        if !snapshot.approvals.is_empty() {
            return Some(ExitReason::PermissionPending);
        }
        snapshot
            .lines
            .iter()
            .any(|line| line.running == Some(true))
            .then_some(ExitReason::AgentRunning)
    }

    fn reopen_upgrade(&mut self) {
        self.restore_question();
        if self.prompt.is_none() {
            self.prompt = self.upgrade.take().map(Prompt::Upgrade);
        }
    }

    fn tick(&mut self) -> bool {
        self.tick_at(Instant::now())
    }

    fn tick_at(&mut self, now: Instant) -> bool {
        self.sync_sessions();
        self.sync_task_details();
        let mut changed = false;
        if let Some(Prompt::RemoteAccess(panel)) = &mut self.prompt {
            changed = panel.tick();
        }
        for excerpt in self.excerpts.values_mut() {
            if !excerpt.revealed
                && now.duration_since(excerpt.first_seen) >= self.thinking_reveal_delay
            {
                excerpt.revealed = true;
                excerpt.text.clone_from(&excerpt.next);
                excerpt.at = now;
                changed = true;
            } else if excerpt.revealed
                && excerpt.next != excerpt.text
                && now.duration_since(excerpt.at) >= Duration::from_millis(500)
            {
                excerpt.text.clone_from(&excerpt.next);
                excerpt.at = now;
                changed = true;
            }
        }
        if now.duration_since(self.git_checked) >= GIT_BRANCH_POLL {
            self.git_checked = now;
            if let Some(branch) = self.git_head.as_deref().and_then(git_branch)
                && self.branch.as_ref() != Some(&branch)
            {
                self.branch = Some(branch);
                changed = true;
            }
        }
        if let Some(Prompt::Tasks(panel)) = &mut self.prompt
            && let Some(snapshot) = &self.snapshot
            && panel.tick(snapshot)
        {
            changed = true;
        }
        if let Some(Prompt::Runtime(panel)) = &mut self.prompt
            && panel.tick(now)
        {
            self.host.send(Command::ListRuntimes);
            changed = true;
        }
        if let Some((_, until)) = &self.notice
            && now >= *until
        {
            self.notice = None;
            changed = true;
        }
        if self.exit_armed_until.is_some_and(|until| now >= until) {
            self.exit_armed_until = None;
        }
        if self.failure.is_none() && self.shell.is_some() {
            changed = true;
        }
        let second = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if !self.card_blocks.is_empty() && second != self.card_second {
            self.card_second = second;
            self.refresh_cards();
            changed = true;
        }
        if self.composer.mention_tick() {
            changed = true;
        }
        if let Some(copying) = &mut self.copying {
            match copying.try_recv() {
                Ok(message) => {
                    self.copying = None;
                    self.finish_copy(message);
                    changed = true;
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    self.copying = None;
                    self.set_notice(t("Could not copy: clipboard unavailable."));
                    changed = true;
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            }
        }
        let finished = match &self.clipboard {
            Some(ClipboardRead::Native(read)) => read.try_recv().ok(),
            Some(ClipboardRead::Terminal(read)) if read.expired(now) => {
                Some(Err("the terminal did not answer".into()))
            }
            _ => None,
        };
        if let Some(source) = finished {
            self.clipboard = None;
            self.paste_clipboard(source);
            changed = true;
        }
        let read = match &self.image_read {
            Some(read) => match read.receive.try_recv() {
                Ok(result) => Some(Ok(result)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(())),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            },
            None => None,
        };
        if let Some(read) = read {
            let pending = self.image_read.take().expect("pending image read");
            match read {
                Ok(Ok(images)) => {
                    self.composer.insert_files(pending.plan, images);
                    self.notice = None;
                }
                Ok(Err(reason)) => self.set_notice(reason),
                Err(()) => self.set_notice(t("The image could not be read")),
            }
            self.settle_pending_attachment();
            changed = true;
        }
        if now.duration_since(self.task_pulse.0) >= TASK_PULSE
            && self.failure.is_none()
            && self
                .activity_snapshot()
                .is_some_and(|snapshot| snapshot.tasks.iter().any(|task| task.finished.is_none()))
        {
            self.task_pulse = (now, (self.task_pulse.1 + 1) % TASK_PULSE_FRAMES.len());
            changed = true;
        }
        if self.running() && self.prompt.is_none() {
            let beat = (now
                .duration_since(self.run_started.unwrap_or(now))
                .as_millis()
                / PULSE.as_millis()) as u64;
            if beat != self.last_pulse {
                self.last_pulse = beat;
                if self.fullscreen {
                    let running: Vec<_> = self
                        .history
                        .iter()
                        .enumerate()
                        .filter_map(|(at, block)| {
                            matches!(
                                block,
                                Block::ToolGroup(group) if group.state == GroupState::Running
                            )
                            .then_some(self.dropped + at)
                        })
                        .collect();
                    for id in running {
                        self.mark_rewritten(id);
                    }
                }
                changed = true;
            }
        }
        changed
    }

    fn handle(&mut self, event: InputEvent) -> Outcome {
        let escape = matches!(&event, InputEvent::Key(key) if key.code == KeyCode::Esc);
        let outcome = self.handle_input(event);
        self.restore_question();
        if self.pending_menu_return.is_some()
            && self.composer.palette_open()
            && self.composer.text() == "/"
        {
            self.pending_menu_return = None;
        } else if self.pending_menu_return.is_some() && self.draft_started_during_update() {
            self.abandon_pending_menu_return();
        }
        if self.palette_return.is_some() {
            let back_to_menu = escape
                && self
                    .prompt
                    .as_ref()
                    .is_none_or(|prompt| matches!(prompt, Prompt::Ask(_) | Prompt::Upgrade(_)));
            if back_to_menu {
                self.restore_command_menu();
            } else if !self.prompt.as_ref().is_some_and(Self::command_panel) {
                self.palette_return = None;
            }
        }
        self.restore_stashed_draft();
        outcome
    }

    fn restore_stashed_draft(&mut self) {
        if (self.prompt.is_none() || self.decision_allows_commands())
            && !self.composer.palette_open()
            && self.palette_return.is_none()
            && self.pending_menu_return.is_none()
            && !self.has_active_draft()
        {
            if let Some((composer, opening, line_title)) = self.take_stashed_draft() {
                self.leave_send_now_composer();
                if let Some(draft) = composer {
                    self.composer.put_draft(draft);
                }
                self.line_draft = opening;
                self.line_title = line_title;
                self.sync_line_title();
            } else if let Some(pending) = &mut self.send_now
                && pending.restore_on_return
            {
                if let Some(draft) = pending.draft.as_deref() {
                    self.composer.put_draft(draft.clone());
                }
                pending.in_composer = true;
                pending.restore_on_return = false;
            } else if let Some(draft) = self.unsent_send_now.pop_front() {
                self.leave_send_now_composer();
                self.composer.put_draft(draft);
            }
        }
    }

    fn abandon_pending_menu_return(&mut self) {
        self.pending_menu_return = None;
        self.clear_stashed_draft();
    }

    fn draft_started_during_update(&self) -> bool {
        self.has_active_draft()
    }

    fn attachment_read_pending(&self) -> bool {
        self.clipboard.is_some() || self.image_read.is_some()
    }

    fn settle_pending_attachment(&mut self) {
        if self.pending_menu_return.is_none() {
            return;
        }
        if self.has_active_draft() {
            self.abandon_pending_menu_return();
        } else if !self.attachment_read_pending() {
            self.pending_menu_return = None;
            self.restore_stashed_draft();
        }
    }
}

impl<'a> Layout<'a> {
    fn new(cols: usize) -> Self {
        Self { cols, tools: None }
    }

    fn offsets(self, group: &ToolGroup, p: &Palette) -> std::borrow::Cow<'a, ToolOffsets> {
        match self.tools {
            Some(offsets) => std::borrow::Cow::Borrowed(offsets),
            None => {
                let width = self.cols.saturating_sub(2 + MARGIN).max(1);
                std::borrow::Cow::Owned(lay_out_group(group, width, p, RUNNING_MARK).1)
            }
        }
    }
}

impl Document for App {
    fn overlay_item(&self, row: usize) -> Option<(std::ops::Range<usize>, String)> {
        if !self.fullscreen {
            return None;
        }
        match &self.prompt {
            Some(Prompt::Tasks(panel)) => panel
                .mouse_item(row)
                .map(|(cells, id)| (cells, format!("tasks/{id}"))),
            Some(Prompt::Sessions(panel)) => panel
                .mouse_item(row)
                .map(|(cells, id)| (cells, format!("sessions/{id}"))),
            Some(Prompt::Lines(panel)) => panel
                .mouse_item(row)
                .map(|(cells, id)| (cells, format!("lines/{id}"))),
            Some(Prompt::Timeline(panel)) => panel
                .mouse_item(row)
                .map(|(cells, id)| (cells, format!("timeline/{id}"))),
            _ => None,
        }
    }

    fn panel_thought(&self, key: &str, body: bool) -> bool {
        if !self.fullscreen || self.prompt.is_some() {
            return false;
        }
        let Some(snapshot) = &self.snapshot else {
            return false;
        };
        let Some(side) = &snapshot.side else {
            return false;
        };
        side.rows.iter().any(|row| {
            row.kind == RowKind::Thinking
                && self.panel_thought_key(row) == key
                && (!body
                    || self
                        .thinking_choices
                        .get(&(snapshot.session_id.clone(), side.id.clone()))
                        .and_then(|choices| choices.get(&row.row_id))
                        .copied()
                        .unwrap_or(self.shown_thinking_detail() == Detail::Expanded))
        })
    }

    fn has_detail_rail(&self, block: Option<usize>, row: usize) -> bool {
        match block {
            Some(id) => {
                row >= 2
                    && id.checked_sub(self.dropped()).is_some_and(|index| {
                        matches!(
                            self.active_history().get(index),
                            Some(
                                Block::Thinking { expanded: true, .. }
                                    | Block::Compaction { expanded: true, .. }
                            )
                        )
                    })
            }
            None => self.live_thought(row).is_some_and(|(_, start)| row > start),
        }
    }

    fn collapsible_body(
        &self,
        block: Option<usize>,
        layout: Layout<'_>,
        row: usize,
    ) -> Option<(String, usize)> {
        if let Some(target) = self.thinking_body(block, layout.cols, row) {
            return Some(target);
        }
        let hit = self.tool_group_at(block, row, layout)?;
        let (node, header) = hit.offsets.body_disclosure_at(hit.group, hit.row)?;
        Some((
            serde_json::to_string(&(
                "tool",
                self.tool_scope(),
                self.member_target.as_ref(),
                self.tool_gesture,
                &hit.group.id,
                node,
            ))
            .expect("tool body identity is JSON"),
            hit.start + header,
        ))
    }

    fn disclosure(&self, block: Option<usize>, layout: Layout<'_>, row: usize) -> Option<String> {
        let hit = self.tool_group_at(block, row, layout)?;
        let (node, _) = hit.offsets.disclosure_at(hit.group, hit.row)?;
        if self.shows_member() {
            return Some(
                serde_json::to_string(&(self.member_target.as_ref(), node))
                    .expect("tool identity is JSON"),
            );
        }
        Some(serde_json::to_string(&(self.tool_scope(), node)).expect("tool identity is JSON"))
    }

    fn tool_rows(&self, index: usize, layout: Layout<'_>) -> Vec<usize> {
        let Block::ToolGroup(group) = &self.active_history()[index] else {
            return Vec::new();
        };
        layout
            .offsets(group, &self.palette)
            .disclosure_rows(group)
            .into_iter()
            .map(|row| row + 1)
            .collect()
    }

    fn rewritten(&self, since: u64) -> (u64, Option<Vec<usize>>) {
        if self.shows_member() {
            return (self.member_rewrites, None);
        }
        let count = (self.rewrites - since) as usize;
        let ids = (count <= self.rewrite_log.len())
            .then(|| self.rewrite_log.iter().rev().take(count).copied().collect());
        (self.rewrites, ids)
    }

    fn cards(&self, index: usize) -> Vec<String> {
        if self.shows_member() {
            return Vec::new();
        }
        match &self.history[index] {
            Block::ToolGroup(group) => card_actions(group).into_iter().map(str::to_owned).collect(),
            Block::Line { id, .. } => vec![id.clone()],
            Block::LoadMore(_) => vec![LOAD_MORE.to_owned()],
            _ => Vec::new(),
        }
    }

    fn card_rows(&self, index: usize, layout: Layout<'_>, card: &str) -> Option<(usize, usize)> {
        if self.shows_member() {
            return None;
        }
        let group = match &self.history[index] {
            Block::ToolGroup(group) => group,
            Block::Line { .. } | Block::LoadMore(_) => {
                return Some((1, self.rows(index, layout.cols).len()));
            }
            _ => return None,
        };
        let (start, end) = layout
            .offsets(group, &self.palette)
            .card_rows(group, card)?;
        Some((start + 1, end + 1))
    }

    fn card_at(&self, index: usize, layout: Layout<'_>, row: usize) -> Option<String> {
        if self.shows_member() {
            return None;
        }
        let group = match &self.history[index] {
            Block::ToolGroup(group) => group,
            Block::Line { id, .. } => return (row > 0).then(|| id.clone()),
            Block::LoadMore(_) => return (row > 0).then(|| LOAD_MORE.to_owned()),
            _ => return None,
        };
        layout
            .offsets(group, &self.palette)
            .action_at(group, row.checked_sub(1)?)
            .map(str::to_owned)
    }

    fn dropped(&self) -> usize {
        if self.shows_member() { 0 } else { self.dropped }
    }

    fn len(&self) -> usize {
        self.active_history().len()
    }

    fn is_tool_group(&self, index: usize) -> bool {
        matches!(self.active_history()[index], Block::ToolGroup(_))
    }

    fn layout(&self, index: usize, cols: usize) -> BlockRows {
        let source = &self.active_history()[index];
        if let Block::ToolGroup(group) = source {
            let width = cols.saturating_sub(2 + MARGIN).max(1);
            let (rows, offsets) = lay_out_group(
                group,
                width,
                &self.palette,
                PULSE_FRAMES[self.last_pulse as usize % PULSE_FRAMES.len()],
            );
            return BlockRows {
                rows: raw_rows(&chunk(&rows)).collect(),
                tools: Some(offsets),
            };
        }
        BlockRows {
            rows: self.rows(index, cols),
            tools: None,
        }
    }

    fn estimate(&self, index: usize, cols: usize) -> usize {
        match &self.active_history()[index] {
            Block::Assistant(text) => {
                let width = cols.saturating_sub(2 + MARGIN).max(1);
                1 + text
                    .lines()
                    .map(|line| display_width(line).div_ceil(width).max(1))
                    .sum::<usize>()
            }
            _ => self.rows(index, cols).len(),
        }
    }

    fn message(&self, index: usize) -> Option<&str> {
        if self.shows_member() {
            return None;
        }
        match &self.history[index] {
            Block::User { text, .. } => Some(text),
            _ => None,
        }
    }

    fn copy_message(&self, index: usize) -> Option<(&str, bool)> {
        match &self.active_history()[index] {
            Block::User {
                text, display, cut, ..
            } => {
                let media = cfg!(target_os = "macos")
                    && cut.is_some()
                    && !self.shows_member()
                    && CopiedMessage::may_have_attachments(text, display.as_deref())
                    && !crate::media::clipboard::terminal::native_unreachable();
                Some((display.as_deref().unwrap_or(text), media))
            }
            _ => None,
        }
    }

    fn cut(&self, index: usize) -> Option<u64> {
        if self.shows_member() {
            return None;
        }
        match &self.history[index] {
            Block::User { cut, .. } => *cut,
            _ => None,
        }
    }

    fn branch(&self, index: usize) -> Option<&str> {
        if self.shows_member() {
            return None;
        }
        match &self.history[index] {
            Block::User { branch, .. } => branch.as_deref(),
            _ => None,
        }
    }
}
