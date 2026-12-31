pub(crate) mod submission;

use crate::model::shell::ShellResult;
use crate::model::view::{MemberConversationState, TaskOutputState, TaskTarget, ViewSnapshot};
use crate::wire::Configuration;

pub const DIM_OAUTH_ID: &str = "dimcode-api-oauth";

pub const ACCOUNT_NAMESPACE: &str = "account";

pub const BRANCH_CREATE_TITLE_FEATURE: &str = "session.branch_create.title";
pub const BRANCH_CREATE_KEY_FEATURE: &str = "session.branch_create.creation";

#[derive(Debug, Clone, PartialEq)]
pub enum DraftPart {
    File {
        path: std::path::PathBuf,
        label: String,
        target_image: bool,
    },
    Text(String),
    Paste(String),
    Block(dim_agent_types::ContentBlock),
}

impl DraftPart {
    pub(crate) fn needs_preparation(&self) -> bool {
        match self {
            Self::Paste(_) | Self::File { .. } => true,
            Self::Block(dim_agent_types::ContentBlock::Image { source }) => {
                source.source_type == dim_agent_types::ImageSourceType::Base64
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantScope {
    Session,
    Workspace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantRequest {
    pub path: String,
    pub kind: String,
    pub mode: String,
    pub scope: GrantScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionSnapshot {
    pub revision: String,
    pub sandbox: bool,
    pub network: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestionSetting {
    pub revision: String,
    pub document: dim_agent_capabilities::agent_loop::prompt_suggestion::PromptSuggestionConfig,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompactionSetting {
    pub revision: String,
    pub document: dim_agent_types::compaction_settings::CompactionSettings,
    pub capacity: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptField {
    Base,
    Summary,
    Skills,
}

impl PromptField {
    pub const ALL: [Self; 3] = [Self::Base, Self::Summary, Self::Skills];

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "base" => Some(Self::Base),
            "summary" => Some(Self::Summary),
            "skills" => Some(Self::Skills),
            _ => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Summary => "summary",
            Self::Skills => "skills",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct PromptSetting {
    pub revision: String,
    pub document: serde_json::Value,
}

impl PromptSetting {
    pub fn text(&self, field: PromptField) -> Option<&str> {
        self.document
            .get(field.key())
            .and_then(serde_json::Value::as_str)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxBackend {
    pub unavailable: Option<String>,
    pub write_only: Option<String>,
    pub strict_workspace: Option<bool>,
}

impl<'de> serde::Deserialize<'de> for SandboxBackend {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Reply {
            available: bool,
            #[serde(default)]
            write_only: bool,
            #[serde(default)]
            strict_workspace: Option<bool>,
            #[serde(default)]
            reason: Option<String>,
        }
        let reply = Reply::deserialize(deserializer)?;
        let (unavailable, write_only) = match (reply.available, reply.write_only) {
            (false, _) => (
                Some(
                    reply
                        .reason
                        .ok_or_else(|| serde::de::Error::missing_field("reason"))?,
                ),
                None,
            ),
            (true, true) => (
                None,
                Some(
                    reply
                        .reason
                        .ok_or_else(|| serde::de::Error::missing_field("reason"))?,
                ),
            ),
            (true, false) => (None, None),
        };
        Ok(Self {
            unavailable,
            write_only,
            strict_workspace: reply.strict_workspace,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitMode {
    Queue,
    Steer,
}

impl SubmitMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Steer => "steer",
        }
    }

    pub fn opposite(self) -> Self {
        match self {
            Self::Queue => Self::Steer,
            Self::Steer => Self::Queue,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionsScope {
    Local(Option<Vec<String>>),
    All,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Home,
    Session(String),
}

pub enum Command {
    ToolOrigin {
        session_id: String,
        projection_id: u64,
        branch_id: String,
        request_id: String,
        call_id: String,
        inherited: bool,
    },
    Report(crate::projection::report::Request),
    CompactionDetails {
        projection_id: u64,
        targets: std::collections::BTreeSet<crate::model::view::CompactionTarget>,
    },
    Submit {
        text: String,
        mode: SubmitMode,
        line: String,
        session: Origin,
    },
    DeliverDraft {
        draft: std::sync::Arc<crate::model::session::submission::PreparedDraft>,
        reconcile: bool,
    },
    SubmitDraft {
        submission_id: String,
        preparation: Option<tokio_util::sync::CancellationToken>,
        parts: Vec<DraftPart>,
        mode: SubmitMode,
        line: String,
        session: Origin,
    },
    ReadToolMode,
    SetToolMode {
        mode: String,
        session: Origin,
    },
    ListEnvironments,
    EnvSetDefault {
        target: String,
    },
    EnvAttach {
        target: String,
        make_default: bool,
    },
    EnvConnectE2b {
        make_default: bool,
    },
    EnvDetach {
        target: String,
    },
    Stop {
        line: String,
        session: Origin,
    },
    Approval {
        request_id: String,
        branch_id: String,
        allow: bool,
        remember: bool,
        grant: Option<GrantRequest>,
    },
    RetryApproval {
        request_id: String,
        branch_id: String,
    },
    AskAnswers {
        session_id: String,
        call: crate::model::question::Call,
        answers: Vec<crate::model::question::Answer>,
    },
    AskCancel {
        session_id: String,
        call: crate::model::question::Call,
    },
    StopQuestion {
        session_id: String,
        branch_id: String,
        stop_turn: bool,
    },
    InputControl {
        input_id: String,
        action: &'static str,
    },
    SubmitNow {
        line: String,
        session: Origin,
    },
    StopTask {
        session_id: String,
        projection_id: u64,
        target: TaskTarget,
    },
    WatchTaskOutput {
        projection_id: u64,
        target: Option<TaskTarget>,
    },
    FocusLine(String),
    CloseSide,
    EndLine {
        session_id: String,
        projection_id: u64,
        branch_id: String,
    },
    SetDefaultLine {
        session_id: String,
        projection_id: u64,
        branch_id: String,
    },
    OpenLine {
        session_id: String,
        projection_id: u64,
        parent: String,
        at: u64,
        prompt: String,
        title: Option<String>,
    },
    Fork {
        session_id: String,
        projection_id: u64,
        at: u64,
    },
    WatchMember {
        projection_id: u64,
        member: Option<(String, TaskTarget)>,
    },
    TaskHistory {
        projection_id: u64,
    },
    StopTasks {
        session_id: String,
        projection_id: u64,
    },
    StopMember {
        session_id: String,
        projection_id: u64,
        member_id: String,
    },
    WorkflowControl {
        session_id: String,
        projection_id: u64,
        run_id: String,
        action: crate::model::view::WorkflowAction,
    },
    NewSession,
    DeleteSession {
        session_id: String,
        name: String,
    },
    Resume(String),
    FindRepository {
        picker: uuid::Uuid,
    },
    ListSessions {
        id: String,
        query: String,
        cursor: Option<String>,
        show_acp: bool,
        scope: SessionsScope,
    },
    ListActiveSessions {
        id: String,
    },
    CloseSessions,
    ListModels,
    QueryModels {
        query: String,
        after: Option<dim_agent_types::ModelId>,
    },
    ReadIsolation,
    SaveIsolation {
        expected_revision: String,
        sandbox: bool,
        network: bool,
    },
    ReadAutoReview,
    SaveAutoReview {
        expected_revision: String,
        model: Option<dim_agent_types::ModelId>,
        decision_model: Option<dim_agent_types::ModelId>,
    },
    Suggest {
        turn_id: String,
    },
    SuggestionRespond {
        turn_id: String,
        accept: bool,
    },
    ReadSuggestionSetting,
    SaveSuggestionSetting {
        expected_revision: String,
        enabled: bool,
        max_chars: u32,
        max_unused: u32,
    },
    ReadCompactionSetting,
    SaveCompactionSetting {
        expected_revision: String,
        document: dim_agent_types::compaction_settings::CompactionSettings,
        provider_id: String,
        model_id: String,
        entry: Option<dim_agent_types::compaction_settings::CompactionWindowSpec>,
    },
    ReadPromptSettings,
    SavePromptSetting {
        field: PromptField,
        text: String,
        revision: String,
        request: u64,
    },
    ResetPromptSetting {
        field: PromptField,
        revision: String,
        request: u64,
    },
    ClearModelPreferences {
        query: String,
        batches: usize,
        provider_id: String,
        model_id: String,
        expected_version: u32,
    },
    Usage {
        line: String,
        session: Origin,
    },
    Earlier {
        line: String,
        session: Origin,
        report_start: bool,
    },
    Export(crate::commands::export::Format),
    Copy {
        line: String,
        session: Origin,
    },
    Compact {
        focus: Option<String>,
        line: String,
        session: Origin,
    },
    Rename(Option<String>),
    Goal {
        request: crate::model::goal::Request,
        line: String,
        session: Origin,
        draft: String,
    },
    Loop {
        request: crate::model::loop_view::Request,
        line: String,
        session: Origin,
        draft: String,
    },
    SetPermission {
        change: crate::args::permission::PresetSelection,
        session: Origin,
        line: String,
    },
    ListProviders,
    Provider(ProviderAction),
    OauthStart(OauthStart),
    OauthCancel,
    OauthPaste(String),
    RefreshAccountModels {
        provider_id: String,
        attempt: u64,
    },
    LoginStatus(String),
    ChatGptProfiles,
    SelectChatGptProfile {
        profile_id: String,
        attempt: u64,
    },
    LoginUsage(String),
    ToggleWeb,
    CheckUpdate,
    Logout(AccountTarget),
    ShellRun {
        run_id: String,
        command: String,
        private: bool,
        line: String,
        session: Origin,
    },
    ShellStop {
        run_id: String,
    },
    Mcp(String),
    Recording(String),
    ListPlugins,
    Management(ManagementRequest),
    SetLocale(&'static str),
    Plugin(PluginAction),
    ListRuntimes,
    Runtime(RuntimeAction),
    Configure {
        text: String,
        line: String,
        session: Origin,
    },
    SelectModel {
        provider_id: String,
        model_id: String,
        reasoning_effort: Option<String>,
        label: String,
    },
    ReadModelPolicy,
    SetModelPolicy {
        expected_revision: String,
        policy: SubagentModelPolicy,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Area {
    Skills,
    Hooks,
    Mcp,
    Scheduled,
    Models { provider_id: String },
    Workflow,
    Permissions,
    WorkspaceGrants,
}

impl Area {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Skills => "skills",
            Self::Hooks => "hooks",
            Self::Mcp => "mcp",
            Self::Scheduled => "scheduled",
            Self::Models { .. } => "models",
            Self::Workflow => "workflow",
            Self::Permissions => "permissions",
            Self::WorkspaceGrants => "workspace-grants",
        }
    }

    pub fn per_entry(&self) -> bool {
        matches!(
            self,
            Self::Scheduled | Self::Mcp | Self::Models { .. } | Self::Workflow
        )
    }

    pub fn names_workspace(&self) -> bool {
        matches!(
            self,
            Self::Skills | Self::Hooks | Self::Mcp | Self::Workflow | Self::WorkspaceGrants
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ManagementAction {
    List,
    Toggle {
        id: String,
        source: Option<String>,
        enabled: bool,
    },
    Reload,
    Save {
        id: Option<String>,
        source: Option<String>,
        expected_revision: String,
        document: serde_json::Value,
    },
    Add {
        document: serde_json::Value,
    },
    Remove {
        id: String,
        source: Option<String>,
    },
    Run {
        id: String,
        source: Option<String>,
        document: Option<serde_json::Value>,
        seed: Option<serde_json::Value>,
    },
    Inspect {
        id: String,
        source: Option<String>,
    },
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Entry {
    pub id: String,
    pub source: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub file_path: String,
    pub enabled: bool,
    pub shadowed_by: Option<String>,
    #[serde(default = "invocable")]
    pub user_invocable: bool,
}

fn invocable() -> bool {
    true
}

impl Entry {
    pub fn can_use(&self) -> bool {
        self.enabled
            && self.shadowed_by.is_none()
            && self.user_invocable
            && dim_agent_types::skill_token::names_a_token(&self.name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ManagementRequest {
    pub area: Area,
    pub action: ManagementAction,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ManagementView {
    pub title: Option<String>,
    pub revision: Option<String>,
    pub document: Option<serde_json::Value>,
    pub create: Option<serde_json::Value>,
    pub actions: Vec<ActionKind>,
    pub groups: Vec<ManagementGroup>,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ManagementGroup {
    pub heading: String,
    pub entries: Vec<ManagementEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ManagementEntry {
    pub id: String,
    pub source: Option<String>,
    pub label: String,
    pub detail: Vec<String>,
    pub enabled: Option<bool>,
    pub states: Vec<EntryState>,
    pub actions: Vec<ActionKind>,
    pub remove_verb: RemoveVerb,
    pub document: Option<EntryDocument>,
    pub run: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RemoveVerb {
    #[default]
    Remove,
    Reset,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntryDocument {
    pub revision: String,
    pub document: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryState {
    Invalid,
    Shadowed { by: String },
    Unavailable,
    ReadOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    UseSkill,
    Toggle,
    Edit,
    Reload,
    Add,
    Remove,
    Run,
    Inspect,
}

#[derive(Debug, Clone)]
pub struct ManagementReply {
    pub request: ManagementRequest,
    pub result: ManagementResult,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ManagementResult {
    View {
        view: Box<ManagementView>,
        note: Option<String>,
    },
    Applied {
        note: Option<String>,
        read_error: String,
    },
    Detail(ManagementDetail),
    Refused(ManagementRefusal),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ManagementDetail {
    pub title: String,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ManagementRefusal {
    Conflict {
        message: String,
        view: Result<Box<ManagementView>, String>,
    },
    Refused(String),
}

impl std::fmt::Display for ManagementRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { message, view } => match view {
                Ok(_) => formatter.write_str(message),
                Err(error) => write!(formatter, "{message} {error}"),
            },
            Self::Refused(message) => formatter.write_str(message),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PluginAction {
    Enable(String),
    Disable(String),
    Reload(String),
    Install(std::path::PathBuf),
    InstallOptional(String),
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginItem {
    pub name: String,
    #[serde(rename = "use")]
    pub in_use: Option<String>,
    pub off: bool,
    pub locked: bool,
    pub candidates: Vec<PluginCandidate>,
    pub status: Option<String>,
    pub error: Option<String>,
    #[serde(default)]
    pub waiting_for: Vec<String>,
    #[serde(default)]
    pub refused: Vec<PluginRefusal>,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct PluginCandidate {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct PluginRefusal {
    pub kind: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginReply {
    pub id: Option<String>,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub skipped: Vec<String>,
    #[serde(default)]
    pub restart_required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeSource {
    Download,
    System,
}

impl RuntimeSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::System => "system",
        }
    }

    pub fn flipped(self) -> Self {
        match self {
            Self::Download => Self::System,
            Self::System => Self::Download,
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        [Self::Download, Self::System]
            .into_iter()
            .find(|source| source.as_str() == word)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeAction {
    Install(String),
    Configure {
        name: String,
        source: Option<RuntimeSource>,
        auto: Option<bool>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum RuntimesError {
    Unsupported { version: String },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct RuntimeItem {
    pub name: String,
    pub source: RuntimeSource,
    #[serde(default)]
    pub auto: Option<bool>,
    pub version: Option<String>,
    pub status: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChatGptProfile {
    pub id: String,
    pub label: String,
    pub active: bool,
    pub signed_in: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OauthStart {
    pub attempt: u64,
    pub provider_id: String,
    pub namespace: String,
    pub device: bool,
    pub email: Option<String>,
    pub profile_id: Option<String>,
    pub migrate_legacy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountTarget {
    pub provider_id: String,
    pub namespace: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountDescriptor {
    pub namespace: String,
    pub login_methods: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OauthEvent {
    Url {
        url: String,
        opened: bool,
    },
    Device {
        verification_uri: String,
        verification_uri_complete: Option<String>,
        user_code: String,
    },
    Exchanging,
    #[expect(
        dead_code,
        reason = "no producer: the login flow never reports a slow-down"
    )]
    SlowDown(u64),
    ModelsRefreshed {
        after_login: bool,
        result: Result<(), String>,
    },
    Done(Result<(), Option<String>>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProviderAction {
    Configure {
        provider_id: String,
        expected_version: u32,
        api_key: Option<String>,
        base_url: Option<String>,
        enabled: Option<bool>,
        glued_prefix: Option<Option<String>>,
    },
    Disconnect {
        provider_id: String,
        expected_version: u32,
    },
    Create {
        provider_id: String,
        name: String,
        base_url: String,
        api_key: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Account {
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub plan_expired: Option<bool>,
    pub subscription_url: Option<String>,
    pub plan: Option<UsagePlan>,
    pub credits: Option<UsageCredits>,
    #[serde(default)]
    pub top_ups: Vec<UsageCredits>,
    #[serde(default)]
    pub windows: Vec<UsageWindow>,
    #[serde(default)]
    pub features: Vec<UsageFeature>,
}
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsagePlan {
    pub name: Option<String>,
    pub status: Option<String>,
    pub price_amount: Option<f64>,
    pub price_currency: Option<String>,
    pub price_interval: Option<String>,
    pub expires_at: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCredits {
    pub used_units: Option<u64>,
    pub total_units: Option<u64>,
    pub remaining_units: Option<u64>,
    pub unlimited: Option<bool>,
    pub resets_at: Option<String>,
    pub status: Option<String>,
    pub expires_at: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    pub duration_hours: u64,
    pub token_used: u64,
    pub token_cap: u64,
    pub expires_at: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageFeature {
    pub key: String,
    pub used: Option<u64>,
    pub allowance: Option<u64>,
    pub remaining: Option<u64>,
    pub unit: Option<String>,
    pub unlimited: Option<bool>,
    pub period_end: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ProviderEntry {
    pub id: String,
    pub version: Option<u32>,
    pub name: String,
    pub driver: String,
    pub status: String,
    pub is_current: bool,
    pub enabled: bool,
    #[expect(
        dead_code,
        reason = "set from the provider's source; no panel reads it"
    )]
    pub custom: bool,
    pub base_url: Option<String>,
    pub api_key_preview: Option<String>,
    pub glued_prefix: Option<String>,
    pub account: Option<AccountDescriptor>,
}

#[derive(Debug, Clone)]
pub struct ModelItem {
    pub provider_id: String,
    pub provider_name: String,
    pub provider_version: u32,
    pub model_id: String,
    pub display_name: String,
    pub zdr: bool,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
    pub saved_effort: Option<String>,
    pub outcome: ModelOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelOutcome {
    Identified {
        provider_id: String,
        model_id: String,
        inferred: bool,
    },
    Ambiguous {
        candidates: Vec<String>,
    },
    Unidentified,
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EmptyReason {
    NoModels { listable: bool },
    Mixed { unavailable: usize, disabled: usize },
    Unavailable { count: usize },
    Disabled { count: usize },
    Unreadable,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmptyProvider {
    pub provider_id: String,
    pub provider_name: String,
    pub reason: EmptyReason,
}

#[derive(Debug, Clone)]
pub struct NeedsLimitsProvider {
    pub provider_id: String,
    pub provider_name: String,
    pub count: usize,
    pub candidates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum SubagentModelPolicy {
    Agent,
    Inherit,
    Fixed { model: dim_agent_types::ModelId },
}

#[derive(Debug, Clone)]
pub enum ModelPolicyUpdate {
    Read {
        revision: String,
        policy: SubagentModelPolicy,
        saved: bool,
    },
    Conflict,
    Failed(String),
}

#[derive(Debug, Clone, Default)]
pub struct ModelList {
    pub query: String,
    pub next: Option<dim_agent_types::ModelId>,
    pub models: Vec<ModelItem>,
    pub manage: bool,
    pub current: Option<(String, String)>,
    pub empty: Vec<EmptyProvider>,
    pub limits: Vec<NeedsLimitsProvider>,
}

#[derive(Debug, Clone)]
pub struct SessionItem {
    pub id: String,
    pub title: Option<String>,
    pub preview: Option<String>,
    pub cwd: String,
    pub updated_at: u64,
    pub model: String,
    pub origin: Option<String>,
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSessionItem {
    pub id: String,
    pub title: Option<String>,
    pub cwd: String,
    pub running: bool,
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveSessionsError {
    Unsupported,
    Failed(String),
}

pub fn stored_title(title: Option<&str>) -> Option<&str> {
    let title = title?.trim();
    (!title.is_empty() && !title.eq_ignore_ascii_case("new session")).then_some(title)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoReviewModelOption {
    pub id: dim_agent_types::ModelId,
    pub label: String,
    pub provider_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoReviewSnapshot {
    pub revision: String,
    pub model: Option<dim_agent_types::ModelId>,
    pub decision_model: Option<dim_agent_types::ModelId>,
    pub models: Vec<AutoReviewModelOption>,
    pub decision_models: Vec<AutoReviewModelOption>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchKind {
    New,
    Resumed,
    Forked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextReading {
    pub input: u64,
    pub window: u64,
    pub threshold: u64,
}

impl ContextReading {
    pub fn near_threshold(self) -> bool {
        self.threshold > 0 && u128::from(self.input) * 100 >= u128::from(self.threshold) * 90
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberContext {
    Reading(ContextReading),
    Unanswered,
    Waiting,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactReply {
    Busy,
    Failed(String),
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameReply {
    Titled(String),
    Untitled,
    Unsupported,
    Failed(String),
}

pub(crate) const DELETE_UNSUPPORTED: &str = "This daemon does not support deleting Sessions";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteReply {
    pub session_id: String,
    pub name: String,
    pub outcome: DeleteOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    Deleted,
    NothingRemoved,
    Unsupported,
    ClosedNotRemoved(String),
    Failed(String),
}

impl DeleteOutcome {
    pub fn ends_session(&self) -> bool {
        matches!(self, Self::Deleted | Self::ClosedNotRemoved(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEnvEntry {
    pub target: String,
    pub cwd: String,
    pub online: bool,
    pub os: Option<String>,
    pub arch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEnvs {
    pub envs: Vec<SessionEnvEntry>,
    pub default_env: String,
}

impl SessionEnvs {
    pub fn is_local_only(&self) -> bool {
        self.envs.len() == 1 && self.envs[0].target == "local"
    }

    pub fn active(&self) -> Option<&SessionEnvEntry> {
        self.envs
            .iter()
            .find(|entry| entry.target == self.default_env)
            .or_else(|| self.envs.first())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEnvironmentItem {
    pub target: String,
    pub online: bool,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub home: Option<String>,
}

pub enum Update {
    DraftDelivery {
        id: String,
        result: crate::model::session::submission::Delivery,
    },
    RemoteDraftPrepared {
        session: String,
        line: String,
        mode: SubmitMode,
        parts: Vec<DraftPart>,
        error: Option<String>,
    },
    Reportable {
        error: crate::projection::report::Captured,
        show_error: bool,
    },
    ReportReply {
        panel: u64,
        reply: crate::projection::report::Reply,
    },
    Withdrawn(dim_agent_types::UserInput),
    Stopped {
        error: Option<String>,
    },
    ToolMode {
        mode: String,
        effective: String,
        available: Vec<String>,
        saved: bool,
    },
    SessionEnvironments(Option<SessionEnvs>),
    EnvironmentsPanel {
        session: Option<SessionEnvs>,
        available: Result<Vec<HostEnvironmentItem>, String>,
    },
    LineRefusal {
        projection_id: u64,
        branch_id: String,
        text: String,
    },
    CopyToTerminal(String),
    Exported {
        format: crate::commands::export::Format,
        path: std::path::PathBuf,
    },
    DaemonCapabilities {
        can_drain: bool,
        environments_supported: bool,
    },
    Reconnecting,
    Reconnected {
        same_instance: bool,
        interrupted: bool,
    },
    Ready(Configuration),
    NoModel,
    ModelFeatures {
        images: bool,
        service_tiers: bool,
    },
    Snapshot(Box<ViewSnapshot>),
    ApprovalPending {
        branch_id: String,
        request_id: String,
    },
    QuestionReply {
        session_id: String,
        call: crate::model::question::Call,
        reply: crate::model::question::Reply,
    },
    TaskOutput {
        projection_id: u64,
        target: TaskTarget,
        text: Option<String>,
        state: TaskOutputState,
    },
    MemberConversation {
        projection_id: u64,
        session_id: String,
        target: TaskTarget,
        snapshot: Box<ViewSnapshot>,
        state: MemberConversationState,
        model: Option<String>,
        context: Option<MemberContext>,
    },
    #[expect(
        dead_code,
        reason = "no producer: nothing reports a changed-file count"
    )]
    FilesChanged(usize),
    Switched {
        session_id: String,
        kind: SwitchKind,
        cwd: Option<String>,
    },
    Skills(Vec<Entry>),
    Sessions {
        id: String,
        paged: bool,
        result: Result<(Vec<SessionItem>, Option<String>), String>,
    },
    ActiveSessions {
        id: String,
        result: Result<Vec<ActiveSessionItem>, ActiveSessionsError>,
    },
    RepositoryWorkspaces {
        picker: uuid::Uuid,
        workspaces: Vec<String>,
    },
    ModelDefault {
        folder: Option<String>,
        model: String,
    },
    Notice(String),
    DimSubscriptionExpired(Option<String>),
    SubmitNotSent(String),
    DraftNotSent {
        parts: Vec<DraftPart>,
        message: String,
    },
    Upgrade(crate::commands::update::Offer),
    UpgradeChecked(Result<Option<crate::commands::update::Offer>, String>),
    Models {
        query: String,
        after: Option<dim_agent_types::ModelId>,
        result: Result<Vec<ModelList>, String>,
    },
    EffortChoices(Result<crate::client::configure::EffortChoices, String>),
    ModelPolicy(ModelPolicyUpdate),
    Isolation(Result<ExecutionSnapshot, String>),
    IsolationBackend(Result<SandboxBackend, String>),
    AutoReviewSupported(bool),
    AutoReview(Result<AutoReviewSnapshot, String>),
    SuggestionMethods(bool),
    SuggestionSetting(Result<SuggestionSetting, String>),
    CompactionRead(Result<CompactionSetting, String>),
    CompactionWrite {
        result: Result<CompactionSetting, String>,
        raised: Option<(u64, u64)>,
    },
    PromptSettings {
        result: Result<PromptSetting, String>,
        field: Option<PromptField>,
        request: Option<u64>,
    },
    TurnCompleted {
        turn_id: String,
    },
    SuggestionOffer {
        turn_id: String,
        text: String,
    },
    SuggestionCleared {
        turn_id: String,
    },
    SuggestionThrottled,
    Toast(String),
    Permissions(Result<dim_agent_types::PermissionPolicy, String>),
    PermissionsUnknown,
    PermissionSelected(dim_agent_types::PermissionPreset),
    Providers(Result<Vec<ProviderEntry>, String>),
    ProviderResult {
        result: Result<String, String>,
        providers: Result<Vec<ProviderEntry>, String>,
    },
    Plugins(Result<Vec<PluginItem>, String>),
    Management(ManagementReply),
    PluginResult {
        action: PluginAction,
        result: Result<PluginReply, String>,
        plugins: Result<Vec<PluginItem>, String>,
    },
    Runtimes {
        result: Option<Result<(), String>>,
        runtimes: Result<Vec<RuntimeItem>, RuntimesError>,
        plugins: Result<Vec<PluginItem>, String>,
    },
    Login(Result<Option<Account>, String>),
    Usage(Result<Usage, String>),
    UsageReport(Result<Usage, String>),
    Context(Option<ContextReading>),
    Compacted(CompactReply),
    Renamed(RenameReply),
    Deleted(DeleteReply),
    ForkFailed,
    NewSessionDone,
    Oauth {
        attempt: u64,
        event: OauthEvent,
    },
    ChatGptProfiles(Result<Vec<ChatGptProfile>, String>),
    ShellProgress {
        run_id: String,
        text: String,
        skipped: u64,
    },
    ShellDone {
        run_id: String,
        result: Result<ShellResult, String>,
    },
    Report {
        text: String,
        warning: bool,
    },
    Web {
        enabled: bool,
        open: bool,
        url: Option<String>,
    },
    Failed(String),
    StartupFailed {
        message: String,
        resumable: bool,
    },
    Shutdown {
        reason: String,
    },
}

pub trait SessionPort {
    fn send(&self, command: Command);
    fn drain(&self) -> Vec<Update>;
    fn shutdown(self: Box<Self>);
    fn submit(&self, text: String, mode: SubmitMode, line: String, session: Origin) {
        self.send(Command::Submit {
            text,
            mode,
            line,
            session,
        });
    }
    fn stop(&self, line: String, session: Origin) {
        self.send(Command::Stop { line, session });
    }
}

#[cfg(test)]
mod tests {
    use super::PluginItem;
    use serde_json::json;

    #[test]
    fn an_uninstalled_optional_item_decodes() {
        let item: PluginItem = serde_json::from_value(json!({
            "name": "light-ocr",
            "use": null,
            "off": true,
            "locked": false,
            "candidates": [],
            "optional": true,
        }))
        .unwrap();
        assert_eq!(item.name, "light-ocr");
        assert_eq!(item.in_use, None);
        assert!(item.off);
        assert!(!item.locked);
        assert!(item.candidates.is_empty());
        assert_eq!(item.status, None);
        assert_eq!(item.error, None);
        assert!(item.optional);

        let plain: PluginItem = serde_json::from_value(json!({
            "name": "web",
            "use": "default",
            "off": false,
            "locked": false,
            "candidates": [{"id": "default"}],
            "status": "running",
        }))
        .unwrap();
        assert!(!plain.optional);
    }
}
