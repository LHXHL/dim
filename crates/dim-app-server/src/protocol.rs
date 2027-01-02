use dim_agent_capabilities::methods::{RpcError, params};
use dim_agent_capabilities::{SessionMetadata, Title, TitleSource};
use dim_agent_runtime::{ModelId, PermissionPolicy};
pub use dim_agent_types::portable::{
    MAX_PORTABLE_ARCHIVE_BYTES, PORTABLE_ARCHIVE_VERSION, PortableSessionArchive,
};
pub use dim_agent_types::{ClearPreference, ModelPreferenceUpdate, PreferenceUpdate};
use dim_agent_types::{InputMode, JS_MAX_SAFE_INTEGER, JsonObject, UserInput, v1};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use dim_agent_types::PROTOCOL_VERSION;
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) async fn canonical_cwd(cwd: &str) -> Result<std::path::PathBuf, RpcError> {
    if !std::path::Path::new(cwd).is_absolute() {
        return Err(RpcError::invalid("cwd must be an absolute directory"));
    }
    let path = tokio::fs::canonicalize(cwd)
        .await
        .map_err(|_| RpcError::invalid("cwd is not accessible"))?;
    if !tokio::fs::metadata(&path)
        .await
        .map_err(|_| RpcError::invalid("cwd is not accessible"))?
        .is_dir()
    {
        return Err(RpcError::invalid("cwd must be a directory"));
    }
    Ok(path)
}

pub(crate) async fn session_cwd(cwd: &str) -> Result<String, RpcError> {
    canonical_cwd(cwd)
        .await?
        .into_os_string()
        .into_string()
        .map_err(|_| RpcError::invalid("cwd must be UTF-8"))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(serde_json::Number),
    String(String),
}
impl<'de> Deserialize<'de> for RequestId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::String(value) => Ok(Self::String(value)),
            Value::Number(number) => {
                let value = number.as_f64().expect("finite JSON number");
                Ok(Self::Number(
                    if value.fract() == 0.0 && value >= 0.0 && value < u64::MAX as f64 {
                        serde_json::Number::from(value as u64)
                    } else if value.fract() == 0.0 && value < 0.0 && value >= i64::MIN as f64 {
                        serde_json::Number::from(value as i64)
                    } else {
                        serde_json::Number::from_f64(value).expect("finite JSON number")
                    },
                ))
            }
            _ => Err(serde::de::Error::custom(
                "Expected a numeric or string request identity",
            )),
        }
    }
}

pub(crate) fn agent_unknown() -> RpcError {
    RpcError::app(-32000, "agent_unknown", "Agent is closed or does not exist")
}

#[derive(Debug)]
pub struct Request {
    pub id: RequestId,
    pub call: Call,
    pub bound_access: BoundAccess,
}

#[derive(Debug, Clone, Copy)]
pub enum BoundAccess {
    Read,
    Write,
    Denied,
}

impl BoundAccess {
    pub fn method(name: &str) -> Self {
        match name {
            "daemon.ping"
            | "session.summaries"
            | "session.active"
            | "session.catalog"
            | "session.catalog.cancel"
            | "session.workspace.summaries"
            | "session.attach"
            | "session.detach"
            | "session.input_lookup"
            | "session.history"
            | "session.history.display"
            | "session.branches"
            | "session.methods"
            | "session.model.get"
            | "session.permission.get"
            | "session.context.usage"
            | "provider.models.query"
            | "worktree.list" => Self::Read,
            "session.create"
            | "session.submit"
            | "approval.respond"
            | dim_agent_types::native_files::UPLOAD
            | "attachment.import"
            | "attachment.put" => Self::Write,
            _ => Self::Denied,
        }
    }

    pub fn feature(name: &str) -> Self {
        match name {
            "session.catalog.origins"
            | "session.catalog.workspaces"
            | "session.catalog.sessionIds"
            | "session.catalog.includeClosed"
            | "session.catalog.archived"
            | "session.attach.expectedCwd"
            | "session.history.latestTurn"
            | "session.input.acrossBranches"
            | "session.submit.authorization.binding"
            | dim_agent_types::APPROVAL_TURN_FEATURE
            | dim_agent_types::SESSION_LAGGED_FEATURE => Self::Read,
            "session.create.launchId"
            | "session.submit.authorization"
            | "session.submit.requireDefault" => Self::Write,
            _ => Self::method(name),
        }
    }

    pub fn allowed(self, writes: bool) -> bool {
        match self {
            Self::Read => true,
            Self::Write => writes,
            Self::Denied => false,
        }
    }
}
#[derive(Debug)]
pub enum Call {
    Hello(Hello),
    Contributed { method: String, params: Value },
    Ping,
    Shutdown(Shutdown),
    Create(Box<Create>),
    ModelPreview(ModelPreview),
    AccountExpiration(AccountExpirationRequest),
    Summaries(Summaries),
    ActiveSessions,
    AttentionWatch,
    AttentionList(AttentionList),
    Catalog(Catalog),
    CatalogCancel(CatalogCancel),
    WorkspaceSummaries(WorkspaceSummaries),
    Attach(Attach),
    Detach(SessionId),
    Submit(Submit),
    InputLookup(InputLookup),
    History(History),
    HistoryStatic(StaticHistory),
    HistoryDisplay(History, DisplayOptions),
    HistoryDetail(HistoryDetail),
    Keys(Keys),
    Stop(Stop),
    Idle(Idle),
    Close(SessionId),
    Delete(Delete),
    Archive(SessionArchive),
    Unarchive(SessionUnarchive),
    Fork(Fork),
    ForkPoint(ForkPoint),
    Export(SessionExport),
    Import(Box<SessionImport>),
    ApprovalRespond(ApprovalRespond),
    BranchCreate(BranchCreate),
    BranchReplace(BranchReplace),
    BranchEnd(BranchEnd),
    BranchSetDefault(BranchSetDefault),
    Branches(Branches),
    BranchGet(BranchRequest),
    BranchRename(BranchRename),
    AgentCreate(AgentCreate),
    AgentList,
    AgentGet(AgentGet),
    AgentUpdate(AgentUpdate),
    AgentDelete(AgentDelete),
    AgentClose(AgentClose),
    AgentDriverProbe(AgentDriverProbe),
    AgentDriverConfigList(AgentDriverConfigList),
    AgentDriverConfigPatch(AgentDriverConfigPatch),
    HostConfigGet(SessionId),
    HostConfigUpdate(UpdateHostConfig),
    BasePromptGet(SessionId),
    BasePromptRefresh(SessionId),
    PermissionGet(BranchRequest),
    PermissionUpdate(UpdatePermission),
    ExecStop(StopExec),
    SessionSkills(BranchRequest),
    ModelGet(GetModel),
    ModelUpdate(UpdateModel),
    PromptRefresh(PromptRefresh),
    SessionMcp(SessionId),
    McpRefresh(SessionId),
    McpAppWidget(McpAppWidget),
    McpAppCall(McpAppCall),
    SessionMethods(SessionId),
    WebOpen(WebOpen),
    WebToggle(WebOpen),
    WebDisable,
    WebStatus,
    UiOpen(UiOpen),
    UiClose(UiClose),
    UiAttach(UiAttach),
    UiStatus,
    UiShutdown(UiShutdown),
    UiReplace(UiReplace),
}

impl Call {
    pub(crate) fn is_execution_session(&self) -> bool {
        matches!(
            self,
            Self::HostConfigGet(_)
                | Self::HostConfigUpdate(_)
                | Self::BasePromptGet(_)
                | Self::BasePromptRefresh(_)
                | Self::PermissionGet(_)
                | Self::PermissionUpdate(_)
                | Self::ExecStop(_)
                | Self::SessionSkills(_)
                | Self::ModelUpdate(_)
                | Self::PromptRefresh(_)
                | Self::SessionMcp(_)
                | Self::McpRefresh(_)
                | Self::McpAppWidget(_)
                | Self::McpAppCall(_)
        )
    }
    pub(crate) fn is_web_entry(&self) -> bool {
        matches!(
            self,
            Self::WebOpen(_) | Self::WebToggle(_) | Self::WebDisable | Self::WebStatus
        )
    }
    pub(crate) fn defaults_to_the_default_branch(&self) -> bool {
        matches!(self, Self::Submit(_) | Self::Stop(_) | Self::Idle(_))
    }
    pub(crate) fn is_ui_host(&self) -> bool {
        matches!(
            self,
            Self::UiOpen(_)
                | Self::UiClose(_)
                | Self::UiAttach(_)
                | Self::UiStatus
                | Self::UiShutdown(_)
                | Self::UiReplace(_)
        )
    }
    pub(crate) fn driver_management_method(&self) -> Option<&'static str> {
        match self {
            Self::AgentDriverProbe(_) => Some("agent.driver.probe"),
            Self::AgentDriverConfigList(_) => Some("agent.driver.config.list"),
            Self::AgentDriverConfigPatch(_) => Some("agent.driver.config.patch"),
            _ => None,
        }
    }
}

pub const WEB_ENTRY_METHODS: [&str; 4] = ["web.open", "web.toggle", "web.disable", "web.status"];
pub const UI_HOST_METHODS: [&str; 6] = [
    "ui.open",
    "ui.close",
    "ui.attach",
    "ui.status",
    "ui.shutdown",
    "ui.replace",
];

pub(crate) const SEARCH_PROJECT: &str = "workspace.files.search_project";
pub const WEB_MANAGEMENT_METHODS: &[&str] = &[
    "report.prepare",
    SEARCH_PROJECT,
    "report.plan",
    "report.generate",
    "report.cancel",
    "ui.extensions.list",
    "provider.management",
    "provider.models.query",
    "provider.management.list",
    "provider.create",
    "provider.update",
    "provider.probe",
    "provider.models.create",
    "provider.models.delete",
    "provider.preferences.update",
    "provider.list",
    "provider.catalog",
    "provider.refresh",
    "provider.model.set_enabled",
    "provider.models.set_enabled",
    "provider.models.edit",
    "provider.models.reset",
    "provider.selection",
    "provider.select",
    "provider.delete",
    "account.providers",
    "account.status",
    "account.recover",
    "account.login.begin",
    "account.login.browser.begin",
    "account.login.browser.complete",
    "account.login.status",
    "account.login.cancel",
    "account.logout",
    "account.usage",
    "account.referral",
    "account.reset_batches",
    "account.apply_reset",
    "account.codex.status",
    "account.codex.recover",
    "account.codex.login.browser.begin",
    "account.codex.login.browser.complete",
    "account.codex.login.status",
    "account.codex.login.cancel",
    "account.codex.logout",
    "account.grok.status",
    "account.grok.recover",
    "account.grok.login.begin",
    "account.grok.login.status",
    "account.grok.login.cancel",
    "account.grok.logout",
    "settings.read",
    "settings.update",
    "skills.catalog",
    "skills.set_enabled",
    "skills.refresh",
    "skills.preview",
    "skills.install",
    "skills.update",
    "skills.remove",
    "skills.installations",
    "permission.rules",
    "permission.set_rules",
    "workspace.grants.list",
    "workspace.grants.add",
    "workspace.grants.remove",
    "collaboration.model_policy",
    "collaboration.set_model_policy",
    "modality.capabilities",
    "modality.configure",
    "modality.task.status",
    "modality.task.list",
    "modality.task.wait",
    "modality.task.cancel",
    "modality.task.result",
    "host.exec_shell.get",
    "host.exec_shell.update",
    "host.execution.backend",
    "mcp.catalog",
    "mcp.configuration",
    "mcp.inspect",
    "mcp.test",
    "mcp.update",
    "mcp.temporary.capabilities",
    "mcp.save",
    "mcp.remove",
    "mcp.set_enabled",
    "mcp.move",
    "mcp.import.sources",
    "mcp.import.preview",
    "mcp.import.apply",
    "mcp.disconnect",
    "mcp.auth.start",
    "mcp.auth.complete",
    "mcp.auth.cancel",
    "mcp.auth.logout",
    "plugin.list",
    "plugin.install",
    "plugin.enable",
    "plugin.disable",
    "plugin.reload",
    "plugin.update",
    "plugin.remove",
    "compat_plugin.list",
    "compat_plugin.inspect",
    "compat_plugin.install",
    "compat_plugin.enable",
    "compat_plugin.disable",
    "compat_plugin.reload",
    "compat_plugin.check_update",
    "compat_plugin.update",
    "compat_plugin.remove",
    "compat_marketplace.add",
    "compat_marketplace.list",
    "compat_marketplace.upgrade",
    "compat_marketplace.remove",
    "compat_marketplace.items",
    "compat_marketplace.page",
    "compat_marketplace.info",
    "compat_marketplace.install",
    "schedule.list",
    "schedule.save",
    "schedule.delete",
    "schedule.set_enabled",
    "schedule.run_now",
    "schedule.history",
    "schedule.subscribe",
    "schedule.unsubscribe",
    "loop.list",
    "eventhub.sources",
    "eventhub.subscriptions",
    "eventhub.subscribe",
    "eventhub.unsubscribe",
    "environments.list",
    "environments.e2b.connect",
    "environments.e2b.disconnect",
    "environments.e2b.status",
    "environments.links.list",
    "environments.links.set",
    "environments.links.remove",
    "environments.links.install",
    "environments.exposure.status",
    "environments.exposure.set",
    "environments.exposure.peers",
    "environments.exposure.revoke",
    "environments.shared.peers",
    "environments.shared.connect",
    "environments.shared.disconnect",
];

pub const WEB_SETTINGS_SOURCES: &[&str] = &["model-log", "execution", "sandbox"];

pub const HOST_INSTRUCTIONS_FEATURE: &str = "session.host_config.instructions";
pub const HOST_INSTRUCTIONS_UPDATE_FEATURE: &str = "session.host_config.update.instructions";
pub const HOST_INSTRUCTIONS_REENABLE_FEATURE: &str =
    "session.host_config.update.instructions.reenable";
pub const HOST_SKILLS_FEATURE: &str = "session.host_config.skills";
pub const HOST_SKILLS_UPDATE_FEATURE: &str = "session.host_config.update.skills";

pub const LOCAL_EXECUTION_METHODS: [&str; 14] = [
    "session.host_config.get",
    "session.host_config.update",
    "session.base_prompt.get",
    "session.base_prompt.refresh",
    "session.permission.get",
    "session.permission.update",
    "session.exec.stop",
    "session.skills",
    "session.model.update",
    "session.prompt.refresh",
    "session.mcp",
    "session.mcp.refresh",
    "session.mcp.app.widget",
    "session.mcp.app.call",
];

pub const BRANCH_CREATE_TITLE_FEATURE: &str = "session.branch_create.title";
pub const BRANCH_CREATE_KEY_FEATURE: &str = "session.branch_create.creation";
pub const BRANCH_REPLACE_FEATURE: &str = "session.branch_replace";
pub(crate) const CANCEL_REQUEST_FEATURE: &str = "session.collaboration.cancel.requestEventId";
pub(crate) const APPEND_REPORT_FEATURE: &str = "session.collaboration.cancel.appendReportFor";
pub const SESSION_ENV_PROVISION_E2B_FEATURE: &str = "session.env.provision.e2b";
pub const SESSION_ENV_ON_DEMAND_FEATURE: &str = "session.env.on_demand";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStateResult {
    pub session_id: String,
    pub servers: Vec<McpServerStatus>,
    pub catalog_error: Option<String>,
    pub closed: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStatus {
    pub id: String,
    pub state: &'static str,
    pub version: Option<String>,
    pub message: Option<String>,
    pub adopted_version: Option<String>,
    pub rejection: Option<McpRejection>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpRejection {
    pub version: String,
    pub reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpAppWidget {
    pub session_id: String,
    pub tool: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpAppCall {
    pub session_id: String,
    pub server: String,
    pub tool: String,
    pub arguments: JsonObject,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchRequest {
    pub session_id: String,
    pub branch_id: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetModel {
    pub session_id: String,
    pub branch_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub through: Option<u64>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateHostConfig {
    pub session_id: String,
    #[serde(deserialize_with = "cursor")]
    pub expected_version: u64,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub tools: Option<Vec<String>>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub append_system_prompt: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub previous_append_system_prompt: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub project_instructions: Option<dim_agent_runtime::InstructionMode>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub user_instructions: Option<dim_agent_runtime::InstructionMode>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub skills: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostConfigResult {
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub append_system_prompt: Option<String>,
    #[serde(
        rename = "projectInstructions",
        skip_serializing_if = "Option::is_none"
    )]
    pub project_instructions: Option<dim_agent_runtime::InstructionMode>,
    #[serde(rename = "userInstructions", skip_serializing_if = "Option::is_none")]
    pub user_instructions: Option<dim_agent_runtime::InstructionMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BasePromptResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<&'static str>,
    pub base: BasePromptTextVersion,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<BasePromptTextVersion>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BasePromptTextVersion {
    pub version: String,
    pub adopted_version: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdatePermission {
    pub session_id: String,
    pub branch_id: String,
    #[serde(deserialize_with = "cursor")]
    pub expected_version: u64,
    pub policy: PermissionPolicy,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StopExec {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub task_id: Option<String>,
    #[serde(default)]
    pub all: bool,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopExecAllResult {
    pub stopped_task_ids: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProviderTarget {
    pub provider_id: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExpectedModel {
    pub provider_id: String,
    pub model_id: String,
    pub through: u64,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateModel {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub expected_model: Option<ExpectedModel>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub provider_id: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub model_id: Option<String>,
    #[serde(default)]
    pub model_preferences: ModelPreferenceUpdate,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub startup: Option<crate::provider::StartupInput>,
    #[serde(default)]
    pub require_expired_route: bool,
}

#[derive(Debug, Serialize)]
pub struct PermissionResult {
    pub version: u64,
    pub policy: PermissionPolicy,
}
#[derive(Debug, Serialize)]
pub struct ConfigurationResult {
    pub outcome: &'static str,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUpdateResult {
    pub model: ModelId,
    pub outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_window_elevation: Option<crate::provider::AutoCompactWindowElevation>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelGetResult {
    pub branch_id: String,
    pub through: u64,
    pub configuration: Option<ModelConfigurationView>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelConfigurationView {
    pub model: ModelId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_provider_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_snapshot: Option<Box<dim_agent_types::ModelCapabilitySnapshot>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_preferences: Option<dim_agent_types::ModelPreferences>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_window: Option<u64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_compact_window_explicit: bool,
}
#[derive(Debug, Serialize)]
pub struct SessionMethodsResult {
    pub methods: Vec<dim_agent_capabilities::methods::MethodListed>,
}
#[derive(Debug, Serialize)]
pub struct SessionSkillsResult {
    pub skills: Vec<dim_agent_capabilities::skills::SkillSummary>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Hello {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub submission_authorization: Option<crate::provider::managed_provider::ExecutionAuthorization>,
    #[serde(deserialize_with = "protocol_version")]
    pub protocol_version: u32,
    pub client_kind: ClientKind,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub client_name: Option<String>,
    #[serde(default)]
    pub features: Vec<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientKind {
    Cli,
    Web,
    Other,
}
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Shutdown {
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub if_idle: bool,
    #[serde(default)]
    pub drain: bool,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub drain_timeout_ms: Option<u64>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelSelection {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub provider: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub model_id: Option<String>,
}
pub use dim_agent_capabilities::CreateWorktree;
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelPreview {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub session_id: Option<String>,
    pub cwd: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub model: Option<ModelSelection>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub model_preferences: Option<crate::provider::ModelPreferences>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub startup: Option<crate::provider::StartupInput>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub agent_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct EnvProvisionProvider(String);

impl EnvProvisionProvider {
    pub const E2B: &'static str = "e2b";

    pub fn e2b() -> Self {
        Self(Self::E2B.to_owned())
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty()
            || raw.len() > 64
            || !raw
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(format!(
                "invalid execution provider {raw:?}: use lowercase ASCII letters, digits, and `-`"
            ));
        }
        Ok(Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl<'de> serde::Deserialize<'de> for EnvProvisionProvider {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateEnvEntry {
    pub target: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub owner: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_demand: bool,
    #[serde(
        default,
        deserialize_with = "optional_non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub provision: Option<EnvProvisionProvider>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum CreateEnvSpec {
    Target(String),
    Detailed(CreateEnvEntry),
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Create {
    #[serde(default)]
    pub additional_directories: Vec<std::path::PathBuf>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub envs: Option<Vec<CreateEnvSpec>>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub default_env: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub model: Option<ModelSelection>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub model_from_session: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub model_preferences: Option<ModelPreferenceUpdate>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub startup: Option<crate::provider::StartupInput>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub system_prompt: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub append_system_prompt: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub project_instructions: Option<dim_agent_runtime::InstructionMode>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub user_instructions: Option<dim_agent_runtime::InstructionMode>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub environment_context: Option<dim_agent_runtime::InstructionMode>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub input_guide: Option<dim_agent_runtime::InstructionMode>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub tools: Option<Vec<String>>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub skills: Option<Vec<String>>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub permission_policy: Option<PermissionPolicy>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub agent_id: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub interactive: Option<bool>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub origin: Option<SessionOrigin>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub language: Option<dim_agent_runtime::ReplyLanguage>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub tool_mode: Option<dim_agent_runtime::ToolMode>,
    #[serde(default, deserialize_with = "optional_worktree")]
    pub worktree: Option<CreateWorktree>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub launch_id: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentCreate {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub profile: Option<crate::agents::AgentProfile>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentGet {
    pub agent_id: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentUpdate {
    pub agent_id: String,
    pub profile: crate::agents::AgentProfile,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDelete {
    pub agent_id: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentClose {
    pub agent_id: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDriverProbe {
    pub agent_id: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDriverConfigList {
    pub agent_id: String,
    pub domain: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cwd: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDriverConfigPatch {
    pub agent_id: String,
    pub domain: String,
    pub scope: dim_agent_capabilities::agent_loop::external_agent::ConfigScope,
    pub entry_id: String,
    pub patch: Value,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub expected_revision: Option<String>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchivedFilter {
    #[default]
    Exclude,
    Include,
    Only,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Summaries {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub include_closed: bool,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub archived: Option<ArchivedFilter>,
}
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Catalog {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub limit: Option<usize>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cursor: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub query: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cwd: Option<Workspaces>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub session_ids: Option<SessionIds>,
    #[serde(default)]
    pub with_preview: bool,
    #[serde(default)]
    pub with_internal: bool,
    #[serde(default)]
    pub with_acp_sessions: bool,
    #[serde(default)]
    pub with_acp_history: bool,
    #[serde(default)]
    pub with_automation_sessions: bool,
    #[serde(default)]
    pub include_closed: bool,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub archived: Option<ArchivedFilter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIds {
    ids: std::collections::BTreeSet<String>,
    submitted: usize,
}

pub const CATALOG_SESSION_IDS_MAX: usize = 200;

impl SessionIds {
    pub(crate) fn into_vec(self) -> Vec<String> {
        self.ids.into_iter().collect()
    }

    pub fn submitted(&self) -> usize {
        self.submitted
    }
}

impl Serialize for SessionIds {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.ids.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SessionIds {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let Value::Array(items) = Value::deserialize(deserializer)? else {
            return Err(serde::de::Error::custom(
                "sessionIds must be a list of Session ids",
            ));
        };
        let submitted = items.len();
        let mut ids = std::collections::BTreeSet::new();
        for item in items {
            match item {
                Value::String(session) => {
                    ids.insert(session);
                }
                _ => return Err(serde::de::Error::custom("sessionIds must hold Session ids")),
            }
        }
        if ids.is_empty() {
            return Err(serde::de::Error::custom(
                "sessionIds must name at least one Session",
            ));
        }
        Ok(Self { ids, submitted })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Workspaces(std::collections::BTreeSet<String>);

impl Workspaces {
    pub(crate) fn into_vec(self) -> Vec<String> {
        self.0.into_iter().collect()
    }
}

impl From<String> for Workspaces {
    fn from(cwd: String) -> Self {
        Self([cwd].into())
    }
}

impl<'de> Deserialize<'de> for Workspaces {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match Value::deserialize(deserializer)? {
            Value::String(workspace) => Ok(Self::from(workspace)),
            Value::Array(items) => {
                let mut workspaces = std::collections::BTreeSet::new();
                for item in items {
                    match item {
                        Value::String(workspace) => {
                            workspaces.insert(workspace);
                        }
                        _ => {
                            return Err(serde::de::Error::custom("cwd must hold workspace paths"));
                        }
                    }
                }
                if workspaces.is_empty() {
                    return Err(serde::de::Error::custom(
                        "cwd must name at least one workspace",
                    ));
                }
                Ok(Self(workspaces))
            }
            _ => Err(serde::de::Error::custom(
                "cwd must be a workspace or a list of workspaces",
            )),
        }
    }
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogResult {
    pub sessions: Vec<SessionSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogCancel {
    pub request_id: RequestId,
}
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceSummaries {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cwds: Option<Workspaces>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub limit: Option<usize>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cursor: Option<String>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSummariesResult {
    pub workspaces: Vec<WorkspaceSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSummary {
    pub cwd: String,
    pub session_count: u64,
    pub non_acp_session_count: u64,
    pub created_at: u64,
    pub latest_updated_at: u64,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionId {
    pub session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Delete {
    pub session_id: String,
    #[serde(default)]
    pub require_inactive: bool,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionArchive {
    pub session_id: String,
    #[serde(default)]
    pub require_inactive: bool,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionUnarchive {
    pub session_id: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Fork {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub additional_directories: Vec<std::path::PathBuf>,
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    #[serde(deserialize_with = "cursor")]
    pub at: u64,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub expected_config: Option<dim_agent_types::SessionConfigExpectation>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub append_system_prompt: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ForkPoint {
    pub session_id: String,
    pub branch_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub anchor: Option<ForkAnchor>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForkAnchor {
    User { id: String },
    Assistant { id: String },
    Result { id: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionExport {
    pub session_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub branch_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_cursor"
    )]
    pub through_seq: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionImport {
    pub cwd: String,
    pub archive: PortableSessionArchive,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub model: Option<ModelSelection>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub system_prompt: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub tools: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub permission_policy: Option<PermissionPolicy>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub agent_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub interactive: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub origin: Option<SessionOrigin>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub language: Option<dim_agent_runtime::ReplyLanguage>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub tool_mode: Option<dim_agent_runtime::ToolMode>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub title: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub import_key: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub launch_key: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Attach {
    pub session_id: String,
    #[serde(default)]
    pub display: bool,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub expected_cwd: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub expected_config: Option<dim_agent_types::SessionConfigExpectation>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Submit {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub authorization: Option<crate::provider::managed_provider::ExecutionAuthorization>,
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_uuid_string")]
    pub submission_id: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    #[serde(default)]
    pub require_default: bool,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub text: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub user: Option<UserInput>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub mode: Option<InputMode>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub web_search: Option<bool>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub references: Option<Vec<dim_agent_types::InputReference>>,
    #[serde(default)]
    pub across_branches: bool,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InputLookup {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    #[serde(deserialize_with = "uuid_string")]
    pub submission_id: String,
    #[serde(default)]
    pub across_branches: bool,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct History {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    #[serde(default, deserialize_with = "optional_cursor")]
    pub after: Option<u64>,
    #[serde(default, deserialize_with = "optional_page_limit")]
    pub limit: Option<usize>,
    #[serde(default, deserialize_with = "optional_cursor")]
    pub through: Option<u64>,
    #[serde(default)]
    pub latest_turn: bool,
    #[serde(default, deserialize_with = "optional_cursor")]
    pub before: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StaticHistory {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    #[serde(default, deserialize_with = "optional_cursor")]
    pub after: Option<u64>,
    #[serde(default, deserialize_with = "optional_cursor")]
    pub through: Option<u64>,
    #[serde(default, deserialize_with = "optional_page_limit")]
    pub limit: Option<usize>,
    #[serde(default)]
    pub display: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySegment {
    pub branch_id: String,
    pub through: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPath {
    pub cwd: String,
    pub default_branch_id: String,
    pub chain: Vec<HistorySegment>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DisplayOptions {
    pub tail: bool,
    pub transcript: bool,
    pub entries: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryDetail {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    pub event_id: String,
    #[serde(deserialize_with = "cursor")]
    pub sequence: u64,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Keys {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    #[serde(default, deserialize_with = "optional_cursor")]
    pub through: Option<u64>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Stop {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub reason: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "optional_uuid_string")]
    pub submission_id: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StopSubmissionOutcome {
    Refused,
    Withdrawn,
    TurnStopped,
    None,
}
#[derive(Debug, Serialize)]
pub struct StopTurnResult {
    pub stopped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<StopSubmissionOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Idle {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
}
pub use dim_agent_types::ApprovalDecision;
pub use dim_agent_types::grant::GrantScope as ApprovalGrantScope;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalRespond {
    pub session_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub branch_id: Option<String>,
    pub request_id: String,
    pub decision: ApprovalDecision,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub grant_scope: Option<ApprovalGrantScope>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchEnd {
    pub session_id: String,
    pub branch_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchSetDefault {
    pub session_id: String,
    pub branch_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptRefresh {
    pub session_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub branch_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Branches {
    pub session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchRename {
    pub session_id: String,
    pub branch_id: String,
    pub title: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchCreate {
    pub session_id: String,
    pub parent_branch_id: String,
    #[serde(deserialize_with = "cursor")]
    pub at: u64,
    pub prompt: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "optional_uuid_string")]
    pub creation_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchReplace {
    pub session_id: String,
    pub parent_branch_id: String,
    #[serde(deserialize_with = "cursor")]
    pub at: u64,
    #[serde(deserialize_with = "uuid_string")]
    pub submission_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub text: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub user: Option<UserInput>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub web_search: Option<bool>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub references: Option<Vec<dim_agent_types::InputReference>>,
}

const BUILTIN_METHODS: [&str; 61] = [
    "hello",
    "daemon.ping",
    "daemon.shutdown",
    "web.open",
    "web.toggle",
    "web.disable",
    "web.status",
    "ui.open",
    "ui.close",
    "ui.attach",
    "ui.status",
    "ui.shutdown",
    "ui.replace",
    "session.create",
    "session.model.preview",
    "account.plan.expiration",
    "session.model.get",
    "session.summaries",
    "session.active",
    "session.attention.watch",
    "session.attention.list",
    "session.catalog",
    "session.catalog.cancel",
    "session.workspace.summaries",
    "session.attach",
    "session.detach",
    "session.submit",
    "session.input_lookup",
    "session.history",
    "session.history.display",
    "session.history.detail",
    "session.history.static",
    "session.keys",
    "session.stop",
    "session.idle",
    "session.close",
    "session.delete",
    "session.archive",
    "session.unarchive",
    "session.fork",
    "session.fork.resolve",
    "session.export",
    "session.import",
    "approval.respond",
    "session.branch_create",
    "session.branch_replace",
    "session.branch_end",
    "session.branch_set_default",
    "session.branches",
    "session.branch.get",
    "session.branch.rename",
    "agent.create",
    "agent.list",
    "agent.get",
    "agent.update",
    "agent.delete",
    "agent.close",
    "agent.driver.probe",
    "agent.driver.config.list",
    "agent.driver.config.patch",
    "session.methods",
];

pub(crate) fn builtin_methods() -> impl Iterator<Item = &'static str> {
    BUILTIN_METHODS.into_iter().chain(LOCAL_EXECUTION_METHODS)
}

pub(crate) fn is_builtin_method(method: &str) -> bool {
    builtin_methods().any(|builtin| builtin == method)
}

pub(crate) fn is_builtin_notification(name: &str) -> bool {
    BUILTIN_NOTIFICATIONS.contains(&name)
}

pub fn decode(bytes: &[u8]) -> Result<Request, (Option<RequestId>, RpcError)> {
    decode_checked(bytes, None)
}

pub fn decode_checked(
    bytes: &[u8],
    bound_writes: Option<bool>,
) -> Result<Request, (Option<RequestId>, RpcError)> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| (None, RpcError::wire(-32700, "Invalid JSON")))?;
    let Value::Object(mut obj) = value else {
        return Err((None, RpcError::wire(-32600, "Expected a JSON-RPC request")));
    };
    let id = obj
        .remove("id")
        .and_then(|id| serde_json::from_value::<RequestId>(id).ok());
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || id.is_none() {
        return Err((id, RpcError::wire(-32600, "Invalid JSON-RPC envelope")));
    }
    let id = id.expect("checked request identity");
    let method = obj
        .remove("method")
        .and_then(|value| match value {
            Value::String(method) => Some(method),
            _ => None,
        })
        .ok_or_else(|| (Some(id.clone()), RpcError::wire(-32600, "Expected method")))?;
    let bound_access = BoundAccess::method(&method);
    if let Some(writes) = bound_writes
        && !bound_access.allowed(writes)
    {
        return Err((Some(id), RpcError::unknown_method()));
    }
    let raw_params = obj
        .remove("params")
        .unwrap_or_else(|| Value::Object(Default::default()));
    let result = (|| -> Result<Call, RpcError> {
        macro_rules! decode_args {
            ($value:expr) => {
                decode_param(&method, $value, bound_writes)
            };
        }
        Ok(match method.as_str() {
            "hello" => Call::Hello(decode_args!(raw_params)?),
            "daemon.ping" => {
                let _: Empty = decode_args!(raw_params)?;
                Call::Ping
            }
            "daemon.shutdown" => Call::Shutdown(decode_args!(raw_params)?),
            "session.create" => Call::Create(Box::new(decode_args!(raw_params)?)),
            "session.model.preview" => Call::ModelPreview(decode_args!(raw_params)?),
            "account.plan.expiration" => Call::AccountExpiration(decode_args!(raw_params)?),
            "session.model.get" => Call::ModelGet(decode_args!(raw_params)?),
            "session.summaries" => Call::Summaries(decode_args!(raw_params)?),
            "session.attention.list" => Call::AttentionList(decode_args!(raw_params)?),
            "session.attention.watch" => {
                let _: Empty = decode_args!(raw_params)?;
                Call::AttentionWatch
            }
            "session.active" => {
                let _: Empty = decode_args!(raw_params)?;
                Call::ActiveSessions
            }
            "session.catalog" => Call::Catalog(decode_args!(raw_params)?),
            "session.catalog.cancel" => Call::CatalogCancel(decode_args!(raw_params)?),
            "session.workspace.summaries" => Call::WorkspaceSummaries(decode_args!(raw_params)?),
            "session.attach" => Call::Attach(decode_args!(raw_params)?),
            "session.detach" => Call::Detach(decode_args!(raw_params)?),
            "session.submit" => {
                let input: Submit = decode_args!(raw_params)?;
                if input.authorization.is_some()
                    && (input.branch_id.as_deref().is_none_or(str::is_empty)
                        || input.submission_id.is_none()
                        || input.text.is_some() == input.user.is_some()
                        || !matches!(input.mode, Some(InputMode::Queue))
                        || input.web_search.is_some()
                        || input.references.is_some())
                {
                    return Err(RpcError::invalid(
                        "Authorized submissions require a branch, submission ID and queued text or user input",
                    ));
                }
                if input.require_default && input.branch_id.as_deref().is_none_or(str::is_empty) {
                    return Err(RpcError::invalid("requireDefault requires a branch"));
                }
                if input.across_branches
                    && (!input.require_default || input.submission_id.is_none())
                {
                    return Err(RpcError::invalid(
                        "acrossBranches requires requireDefault and submissionId",
                    ));
                }
                Call::Submit(input)
            }
            "session.input_lookup" => Call::InputLookup(decode_args!(raw_params)?),
            "session.history" => Call::History(decode_args!(raw_params)?),
            "session.history.static" => Call::HistoryStatic(decode_args!(raw_params)?),
            "session.history.display" => {
                let mut value = raw_params;
                let tail = value
                    .as_object_mut()
                    .and_then(|object| object.remove("tail"))
                    .map(|raw| decode_field_param::<bool>(&method, "tail", raw, bound_writes))
                    .transpose()?
                    .unwrap_or(false);
                let transcript = value
                    .as_object_mut()
                    .and_then(|object| object.remove("transcript"))
                    .map(|raw| decode_field_param::<bool>(&method, "transcript", raw, bound_writes))
                    .transpose()?
                    .unwrap_or(false);
                let entries = value
                    .as_object_mut()
                    .and_then(|object| object.remove("entries"))
                    .map(|raw| decode_field_param::<u32>(&method, "entries", raw, bound_writes))
                    .transpose()?;
                Call::HistoryDisplay(
                    decode_args!(value)?,
                    DisplayOptions {
                        tail,
                        transcript,
                        entries,
                    },
                )
            }
            "session.history.detail" => Call::HistoryDetail(decode_args!(raw_params)?),
            "session.keys" => Call::Keys(decode_args!(raw_params)?),
            "session.stop" => {
                let stop: Stop = decode_args!(raw_params)?;
                if stop.turn_id.is_some() && stop.submission_id.is_some() {
                    return Err(invalid_param_for_connection(
                        &method,
                        bound_writes,
                        Some("submissionId"),
                        "invalid_value",
                        "turnId and submissionId are mutually exclusive",
                    ));
                }
                Call::Stop(stop)
            }
            "session.idle" => Call::Idle(decode_args!(raw_params)?),
            "session.close" => Call::Close(decode_args!(raw_params)?),
            "session.delete" => Call::Delete(decode_args!(raw_params)?),
            "session.archive" => Call::Archive(decode_args!(raw_params)?),
            "session.unarchive" => Call::Unarchive(decode_args!(raw_params)?),
            "session.fork" => Call::Fork(decode_args!(raw_params)?),
            "session.fork.resolve" => Call::ForkPoint(decode_args!(raw_params)?),
            "session.export" => Call::Export(decode_args!(raw_params)?),
            "session.import" => Call::Import(Box::new(decode_args!(raw_params)?)),
            "approval.respond" => Call::ApprovalRespond(decode_args!(raw_params)?),
            "session.branch_create" => Call::BranchCreate(decode_args!(raw_params)?),
            "session.branch_replace" => Call::BranchReplace(decode_args!(raw_params)?),
            "session.branch_end" => Call::BranchEnd(decode_args!(raw_params)?),
            "session.branch_set_default" => Call::BranchSetDefault(decode_args!(raw_params)?),
            "session.branches" => Call::Branches(decode_args!(raw_params)?),
            "session.branch.get" => Call::BranchGet(decode_args!(raw_params)?),
            "session.branch.rename" => Call::BranchRename(decode_args!(raw_params)?),
            "agent.create" => Call::AgentCreate(decode_args!(raw_params)?),
            "agent.list" => {
                let _: Empty = decode_args!(raw_params)?;
                Call::AgentList
            }
            "agent.get" => Call::AgentGet(decode_args!(raw_params)?),
            "agent.update" => Call::AgentUpdate(decode_args!(raw_params)?),
            "agent.delete" => Call::AgentDelete(decode_args!(raw_params)?),
            "agent.close" => Call::AgentClose(decode_args!(raw_params)?),
            "agent.driver.probe" => Call::AgentDriverProbe(decode_args!(raw_params)?),
            "agent.driver.config.list" => Call::AgentDriverConfigList(decode_args!(raw_params)?),
            "agent.driver.config.patch" => Call::AgentDriverConfigPatch(decode_args!(raw_params)?),
            "session.host_config.get" => Call::HostConfigGet(decode_args!(raw_params)?),
            "session.host_config.update" => Call::HostConfigUpdate(decode_args!(raw_params)?),
            "session.base_prompt.get" => Call::BasePromptGet(decode_args!(raw_params)?),
            "session.base_prompt.refresh" => Call::BasePromptRefresh(decode_args!(raw_params)?),
            "session.permission.get" => Call::PermissionGet(decode_args!(raw_params)?),
            "session.permission.update" => Call::PermissionUpdate(decode_args!(raw_params)?),
            "session.exec.stop" => {
                let input: StopExec = decode_args!(raw_params)?;
                if input.all && input.task_id.is_some() {
                    return Err(invalid_param_for_connection(
                        &method,
                        bound_writes,
                        Some("taskId"),
                        "invalid_value",
                        "taskId and all are mutually exclusive",
                    ));
                }
                if !input.all && input.task_id.is_none() {
                    return Err(invalid_param_for_connection(
                        &method,
                        bound_writes,
                        Some("taskId"),
                        "missing_field",
                        "Invalid request parameters",
                    ));
                }
                Call::ExecStop(input)
            }
            "session.skills" => Call::SessionSkills(decode_args!(raw_params)?),
            "session.model.update" => Call::ModelUpdate(decode_args!(raw_params)?),
            "session.prompt.refresh" => Call::PromptRefresh(decode_args!(raw_params)?),
            "session.mcp" => Call::SessionMcp(decode_args!(raw_params)?),
            "session.mcp.refresh" => Call::McpRefresh(decode_args!(raw_params)?),
            "session.mcp.app.widget" => Call::McpAppWidget(decode_args!(raw_params)?),
            "session.mcp.app.call" => Call::McpAppCall(decode_args!(raw_params)?),
            "session.methods" => Call::SessionMethods(decode_args!(raw_params)?),
            "web.open" => Call::WebOpen(decode_args!(raw_params)?),
            "web.toggle" => Call::WebToggle(decode_args!(raw_params)?),
            "web.disable" => {
                let _: Empty = decode_args!(raw_params)?;
                Call::WebDisable
            }
            "web.status" => {
                let _: Empty = decode_args!(raw_params)?;
                Call::WebStatus
            }
            "ui.open" => Call::UiOpen(decode_args!(raw_params)?),
            "ui.close" => Call::UiClose(decode_args!(raw_params)?),
            "ui.attach" => Call::UiAttach(decode_args!(raw_params)?),
            "ui.status" => {
                let _: Empty = decode_args!(raw_params)?;
                Call::UiStatus
            }
            "ui.shutdown" => Call::UiShutdown(decode_args!(raw_params)?),
            "ui.replace" => Call::UiReplace(decode_args!(raw_params)?),
            _ => Call::Contributed {
                method,
                params: raw_params,
            },
        })
    })();
    result
        .map(|call| Request {
            bound_access,
            id: id.clone(),
            call,
        })
        .map_err(|error| (Some(id), error))
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebOpen {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub port: Option<u16>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebOpened {
    pub url: String,
    pub address: std::net::SocketAddr,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatus {
    pub enabled: bool,
    pub open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<std::net::SocketAddr>,
    pub connections: usize,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebToggled {
    pub enabled: bool,
    pub open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<std::net::SocketAddr>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiAttach {
    pub session_id: String,
    pub kind: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub ui_id: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub token: Option<String>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiAttached {
    pub ui_id: String,
    pub generation: u64,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiOpen {
    pub session_id: String,
    pub kind: String,
    pub peer: String,
    pub address: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub replace: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub expected_generation: Option<u64>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiOpened {
    pub ui_id: String,
    pub generation: u64,
    pub token: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiClose {
    pub ui_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub reason: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiLeave {
    pub ui_id: String,
    pub token: String,
    pub exit_code: i32,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiShutdown {
    pub ui_id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub reason: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiReplace {
    pub ui_id: String,
    pub session_id: String,
    pub kind: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub generation: Option<u64>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiInstance {
    pub ui_id: String,
    pub session_id: String,
    pub kind: String,
    pub since_ms: u64,
    pub generation: u64,
    pub state: &'static str,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiStatusResult {
    pub instances: Vec<UiInstance>,
    pub web_connections: usize,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiShutdownNotice {
    pub ui_id: String,
    pub reason: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloResult {
    pub instance_id: String,
    pub server_version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
    pub protocol_version: u32,
    pub daemon_profile: DaemonProfile,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub features: Option<Vec<String>>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum DaemonProfile {
    Product,
    Configured {
        #[serde(rename = "modelConfigSha256")]
        model_config_sha256: String,
    },
    Mock,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PingResult {
    pub sessions: usize,
    pub connections: usize,
    pub server_version: &'static str,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPreviewResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub permission_policy: dim_agent_types::PermissionPolicy,
    pub model: ModelId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_snapshot: Option<Box<dim_agent_types::ModelCapabilitySnapshot>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_preferences: Option<dim_agent_types::ModelPreferences>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_window_elevation: Option<crate::provider::AutoCompactWindowElevation>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountExpiration {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiration: Option<crate::provider::managed_provider::SubscriptionExpiration>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountExpirationRequest {
    pub provider_id: String,
    pub deadline_unix_ms: u64,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateResult {
    pub session_id: String,
    pub model: ModelId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_preferences: Option<dim_agent_types::ModelPreferences>,
    pub sequence: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<crate::environment::worktrees::CreatedWorktreeReply>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_window_elevation: Option<crate::provider::AutoCompactWindowElevation>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkResult {
    pub session_id: String,
    pub sequence: u64,
}

#[derive(Debug, Serialize)]
pub struct ForkPointResult {
    pub at: u64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionExportResult {
    pub archive: PortableSessionArchive,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionImportResult {
    pub session_id: String,
    pub model: ModelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_preferences: Option<dim_agent_types::ModelPreferences>,
    pub imported_events: u64,
    pub sequence: u64,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResult {
    pub deleted: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionOrigin {
    Client,
    Acp,
    Internal,
    Unknown,
    Automation,
}
impl SessionOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Acp => "acp",
            Self::Internal => "internal",
            Self::Unknown => "unknown",
            Self::Automation => "automation",
        }
    }
    pub fn from_stored(value: &str) -> Option<Self> {
        match value {
            "client" => Some(Self::Client),
            "acp" => Some(Self::Acp),
            "internal" => Some(Self::Internal),
            "unknown" => Some(Self::Unknown),
            "automation" => Some(Self::Automation),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleFields {
    pub title: Option<String>,
    pub title_source: Option<TitleSource>,
    pub title_revision: u64,
}
impl From<SessionMetadata> for TitleFields {
    fn from(metadata: SessionMetadata) -> Self {
        let (title, title_source) = match metadata.title {
            Some(Title { text, source }) => (Some(text), Some(source)),
            None => (None, None),
        };
        Self {
            title,
            title_source,
            title_revision: metadata.revision,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub session_id: String,
    pub cwd: String,
    pub model: ModelId,
    pub created_at: u64,
    pub running: bool,
    pub sequence: u64,
    pub attached_clients: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<u64>,
    #[serde(flatten)]
    pub title: Option<TitleFields>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionArchiveResult {
    pub session_id: String,
    pub archived_at: u64,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUnarchiveResult {
    pub session_id: String,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionArchiveChanged {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<u64>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchCursor {
    pub branch_id: String,
    pub sequence: u64,
}
#[derive(Debug)]
pub struct SessionRecord {
    pub info: SessionInfo,
    pub default_branch: BranchCursor,
    pub turn_id: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct AttachResult {
    #[serde(flatten)]
    pub session: SessionInfo,
    #[serde(rename = "defaultBranch")]
    pub default_branch: BranchCursor,
    #[serde(rename = "turnId", skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(rename = "catalogProviderId", skip_serializing_if = "Option::is_none")]
    pub catalog_provider_id: Option<String>,
    #[serde(rename = "capabilitySnapshot", skip_serializing_if = "Option::is_none")]
    pub capability_snapshot: Option<Box<dim_agent_types::ModelCapabilitySnapshot>>,
    #[serde(rename = "modelPreferences", skip_serializing_if = "Option::is_none")]
    pub model_preferences: Option<dim_agent_types::ModelPreferences>,
    #[serde(rename = "autoCompactWindow", skip_serializing_if = "Option::is_none")]
    pub auto_compact_window: Option<u64>,
    #[serde(
        rename = "autoCompactWindowExplicit",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub auto_compact_window_explicit: bool,
}
fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAttention {
    pub pending_approval_count: usize,
    pub pending_question_count: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pending_elicitation_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attention_at: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttentionList {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub limit: Option<usize>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cursor: Option<AttentionCursor>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttentionCursor {
    pub session_id: String,
    pub branch_id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchAttention {
    #[serde(flatten)]
    pub key: AttentionCursor,
    #[serde(flatten)]
    pub attention: SessionAttention,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttentionPage {
    pub branches: Vec<BranchAttention>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<AttentionCursor>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttentionNotice {
    pub session_id: String,
    #[serde(flatten)]
    pub attention: SessionAttention,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchSummary {
    pub default_branch_id: String,
    pub branch_count: u64,
    pub open_branch_count: u64,
    pub has_branches: bool,
}

impl BranchSummary {
    pub(crate) fn from_directory(directory: &dim_agent_runtime::BranchDirectory) -> Self {
        let branch_count = directory.lines.len() as u64;
        let open_branch_count = directory
            .lines
            .iter()
            .filter(|entry| entry.state == dim_agent_runtime::BranchDirectoryState::Open)
            .count() as u64;
        Self {
            default_branch_id: directory.default.clone(),
            branch_count,
            open_branch_count,
            has_branches: branch_count > 1,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    #[serde(flatten)]
    pub attention: Option<SessionAttention>,
    #[serde(flatten)]
    pub session: SessionInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    pub updated_at: u64,
    pub closed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branches: Option<BranchSummary>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveSession {
    pub session_id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCreated {
    pub agent_id: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub agent_id: String,
    pub default: bool,
    pub name: String,
    pub description: String,
    pub sessions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<dim_agent_capabilities::agent_loop::external_agent::DescribeReply>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDetail {
    pub agent_id: String,
    pub default: bool,
    pub name: String,
    pub description: String,
    pub sessions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<dim_agent_capabilities::agent_loop::external_agent::DescribeReply>,
    pub profile: crate::agents::AgentProfile,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SubmissionState {
    Queued,
    Released,
    Deleted,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionReceipt {
    pub branch_id: String,
    pub inserted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<SubmissionState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SubmitResult {
    #[serde(flatten)]
    pub receipt: Option<SubmissionReceipt>,
    pub event: crate::connection::tree_protocol::ProductEvent,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<dim_agent_types::SubmitWarning>,
}
#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum InputLookupResult {
    Accepted {
        #[serde(flatten)]
        receipt: Option<SubmissionReceipt>,
        #[serde(
            rename = "executionAuthorized",
            skip_serializing_if = "std::ops::Not::not"
        )]
        execution_authorized: bool,
        event: crate::connection::tree_protocol::ProductEvent,
    },
    Unknown,
}
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Reply {
    Hello(HelloResult),
    Contributed(Value),
    Ping(PingResult),
    Create(CreateResult),
    ModelPreview(ModelPreviewResult),
    AccountExpiration(AccountExpiration),
    Fork(ForkResult),
    ForkPoint(ForkPointResult),
    Export(SessionExportResult),
    Import(SessionImportResult),
    Deleted(DeleteResult),
    Archived(SessionArchiveResult),
    Unarchived(SessionUnarchiveResult),
    Attach(AttachResult),
    Summaries(Vec<SessionSummary>),
    ActiveSessions(Vec<ActiveSession>),
    Catalog(CatalogResult),
    WorkspaceSummaries(WorkspaceSummariesResult),
    Attention(AttentionPage),
    Submit(SubmitResult),
    InputLookup(InputLookupResult),
    History(crate::connection::tree_protocol::HistoryResult),
    HistoryStatic {
        #[serde(flatten)]
        path: Option<HistoryPath>,
        #[serde(rename = "branchId")]
        branch_id: String,
        #[serde(flatten)]
        page: crate::connection::tree_protocol::HistoryResult,
    },
    HistoryDisplay(crate::connection::tree_protocol::DisplayResult),
    HistoryDetail(Box<serde_json::value::RawValue>),
    Branches(crate::connection::tree_protocol::BranchesResult),
    BranchGet(crate::connection::tree_protocol::BranchDirectoryView),
    BranchRename(crate::connection::tree_protocol::BranchInfo),
    Keys(crate::connection::tree_protocol::KeysResult),
    BranchCreate(crate::connection::tree_protocol::CreateResult),
    BranchReplace(crate::connection::tree_protocol::ReplaceResult),
    BranchSetDefault(crate::connection::tree_protocol::SetDefaultResult),
    Barrier(crate::connection::tree_protocol::BarrierResult),
    StopTurn(StopTurnResult),
    AgentCreated(AgentCreated),
    Agents(Vec<AgentInfo>),
    AgentDetail(AgentDetail),
    AgentDriverProbe(dim_agent_capabilities::agent_loop::external_agent::ProbeReply),
    AgentDriverConfigList(dim_agent_capabilities::agent_loop::external_agent::ConfigListReply),
    AgentDriverConfigPatch(dim_agent_capabilities::agent_loop::external_agent::ConfigPatchReply),
    HostConfig(HostConfigResult),
    BasePrompt(BasePromptResult),
    Permission(PermissionResult),
    ExecEnded(dim_agent_types::ExecEndedData),
    ExecStoppedAll(StopExecAllResult),
    SessionSkills(SessionSkillsResult),
    ModelGet(ModelGetResult),
    ModelUpdate(ModelUpdateResult),
    Configuration(ConfigurationResult),
    McpState(McpStateResult),
    McpWidget(crate::mcp::McpWidgetResult),
    McpAppCall(crate::mcp::McpAppCallResult),
    SessionMethods(SessionMethodsResult),
    WebOpened(WebOpened),
    WebToggled(WebToggled),
    WebStatus(WebStatus),
    UiOpened(UiOpened),
    UiAttached(UiAttached),
    UiStatus(UiStatusResult),
    Empty(Empty),
}
impl Reply {
    pub fn empty() -> Self {
        Self::Empty(Empty {})
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ApprovalCall {
    pub name: String,
    pub input: JsonObject,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    pub session_id: String,
    pub request_id: String,
    pub call: ApprovalCall,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalCancelled {
    pub session_id: String,
    pub request_id: String,
    pub reason: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventNotice {
    pub session_id: String,
    pub event: v1::SharedEvent,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateNotice {
    pub session_id: String,
    pub running: bool,
    pub stopping: bool,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClosedNotice {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaggedNotice {
    pub session_id: String,
}
#[derive(Debug, Serialize)]
pub struct ProgressNotice {
    pub id: RequestId,
    pub method: String,
    pub data: Value,
}
macro_rules! notifications {
    ($(
        $(#[$doc:meta])*
        $variant:ident $( { $($field:ident : $ty:ty),* } )? $( ( $payload:ty ) )? = $wire:literal
    ),+ $(,)?) => {
        #[derive(Debug, Serialize)]
        #[serde(tag = "method", content = "params")]
        pub enum Notification {
            $(
                $(#[$doc])*
                #[serde(rename = $wire)]
                $variant $( { $($field : $ty),* } )? $( ( $payload ) )?,
            )+
        }
        pub(crate) const BUILTIN_NOTIFICATIONS: &[&str] = &[$($wire),+];
    };
}
notifications! {
    AttentionChanged(AttentionNotice) = "session.attention.changed",
    AttentionReset(Empty) = "session.attention.reset",
    ArchiveChanged(SessionArchiveChanged) = "session.archive.changed",
    UiExtensionsChanged { revision: u64 } = "ui.extensions.changed",
    McpState(McpStateResult) = "session.mcp.state",
    UiShutdown(UiShutdownNotice) = "ui.shutdown",
    Event(EventNotice) = "session.event",
    State(StateNotice) = "session.state",
    ApprovalRequest(ApprovalRequest) = "approval.request",
    ApprovalCancelled(ApprovalCancelled) = "approval.cancelled",
    Closed(ClosedNotice) = "session.closed",
    Lagged(LaggedNotice) = "session.lagged",
    TreeEvent(crate::connection::tree_protocol::EventNotice) = "session.event",
    Display(crate::connection::tree_protocol::DisplayNotice) = "session.display",
    BranchState(crate::connection::tree_protocol::StateNotice) = "session.state",
    TreeApprovalRequest(crate::connection::tree_protocol::ApprovalRequest) = "approval.request",
    TreeApprovalCancelled(crate::connection::tree_protocol::ApprovalCancelled) = "approval.cancelled",
    TreeApprovalResolved(crate::connection::tree_protocol::ApprovalResolved) = "approval.resolved",
    ModelProgress(crate::connection::tree_protocol::ModelProgressNotice) = "session.model.progress",
    Notice(crate::connection::tree_protocol::ForwardedNotice) = "session.notice",
    Progress(ProgressNotice) = "management.progress",
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Outbound {
    Success {
        jsonrpc: &'static str,
        id: RequestId,
        result: Reply,
    },
    Error {
        jsonrpc: &'static str,
        id: Option<RequestId>,
        error: RpcError,
    },
    Notice {
        jsonrpc: &'static str,
        #[serde(flatten)]
        notification: Notification,
    },
    Message {
        jsonrpc: &'static str,
        method: String,
        params: serde_json::Map<String, Value>,
    },
}
impl Outbound {
    pub fn result(id: RequestId, result: Result<Reply, RpcError>) -> Self {
        match result {
            Ok(result) => Self::Success {
                jsonrpc: "2.0",
                id,
                result,
            },
            Err(error) => Self::Error {
                jsonrpc: "2.0",
                id: Some(id),
                error,
            },
        }
    }
    pub fn notice(notification: Notification) -> Self {
        Self::Notice {
            jsonrpc: "2.0",
            notification,
        }
    }
    pub fn message(method: String, params: serde_json::Map<String, Value>) -> Self {
        Self::Message {
            jsonrpc: "2.0",
            method,
            params,
        }
    }
}

fn cursor<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    optional_cursor(deserializer).map(|value| value.expect("cursor parser returns a number"))
}

fn page_limit<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
    let value = cursor(deserializer)?;
    if value == 0 {
        return Err(serde::de::Error::custom("Expected a positive page limit"));
    }
    usize::try_from(value).map_err(serde::de::Error::custom)
}

fn optional_page_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<usize>, D::Error> {
    page_limit(deserializer).map(Some)
}

fn uuid_string<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    uuid::Uuid::parse_str(&value).map_err(serde::de::Error::custom)?;
    Ok(value)
}

fn optional_uuid_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    uuid_string(deserializer).map(Some)
}

fn optional_cursor<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    let number = serde_json::Number::deserialize(deserializer)?;
    let value = number
        .as_f64()
        .ok_or_else(|| serde::de::Error::custom("Expected cursor"))?;
    if value < 0.0 || value > JS_MAX_SAFE_INTEGER as f64 || value.fract() != 0.0 {
        return Err(serde::de::Error::custom(
            "Expected a nonnegative safe integer cursor",
        ));
    }
    Ok(Some(value as u64))
}

fn protocol_version<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let number = serde_json::Number::deserialize(deserializer)?;
    let value = number
        .as_f64()
        .ok_or_else(|| serde::de::Error::custom("Expected protocol version"))?;
    if value < 0.0 || value > u32::MAX as f64 || value.fract() != 0.0 {
        return Err(serde::de::Error::custom(
            "Expected an integer protocol version",
        ));
    }
    Ok(value as u32)
}

pub(crate) use dim_agent_capabilities::optional_worktree;

pub(crate) fn optional_non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PathSegment {
    Field(String),
    Index(usize),
}

struct PathTracker {
    current: Vec<PathSegment>,
    failed: Option<Vec<PathSegment>>,
}

impl PathTracker {
    fn new() -> Self {
        Self {
            current: Vec::new(),
            failed: None,
        }
    }

    fn record_failure(&mut self) {
        if self.failed.is_none() {
            self.failed = Some(self.current.clone());
        }
    }

    fn take_path(&mut self) -> Vec<PathSegment> {
        self.failed
            .take()
            .unwrap_or_else(|| std::mem::take(&mut self.current))
    }
}

struct TrackedValue<'a> {
    value: Value,
    tracker: &'a mut PathTracker,
}

macro_rules! forward_tracked {
    ($($method:ident),+ $(,)?) => {
        $(
            fn $method<V: serde::de::Visitor<'de>>(
                self,
                visitor: V,
            ) -> Result<V::Value, Self::Error> {
                let result = serde::Deserializer::$method(self.value, visitor);
                if result.is_err() {
                    self.tracker.record_failure();
                }
                result
            }
        )+
    };
}

impl<'de> serde::Deserializer<'de> for TrackedValue<'_> {
    type Error = serde_json::Error;

    fn deserialize_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = match self.value {
            Value::Array(items) => visitor.visit_seq(TrackedSeq {
                items: items.into_iter(),
                index: 0,
                tracker: self.tracker,
            }),
            Value::Object(map) => visitor.visit_map(TrackedMap {
                entries: map.into_iter(),
                next_value: None,
                current_key: None,
                tracker: self.tracker,
            }),
            other => serde::Deserializer::deserialize_any(other, visitor),
        };
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    forward_tracked!(
        deserialize_bool,
        deserialize_i8,
        deserialize_i16,
        deserialize_i32,
        deserialize_i64,
        deserialize_i128,
        deserialize_u8,
        deserialize_u16,
        deserialize_u32,
        deserialize_u64,
        deserialize_u128,
        deserialize_f32,
        deserialize_f64,
        deserialize_char,
        deserialize_str,
        deserialize_string,
        deserialize_bytes,
        deserialize_byte_buf,
        deserialize_unit,
        deserialize_identifier,
    );

    fn deserialize_option<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = match self.value {
            Value::Null => visitor.visit_none(),
            value => visitor.visit_some(TrackedValue {
                value,
                tracker: self.tracker,
            }),
        };
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    fn deserialize_unit_struct<V: serde::de::Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = serde::Deserializer::deserialize_unit_struct(self.value, name, visitor);
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    fn deserialize_newtype_struct<V: serde::de::Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = visitor.visit_newtype_struct(TrackedValue {
            value: self.value,
            tracker: self.tracker,
        });
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    fn deserialize_seq<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = match self.value {
            Value::Array(items) => visitor.visit_seq(TrackedSeq {
                items: items.into_iter(),
                index: 0,
                tracker: self.tracker,
            }),
            other => serde::Deserializer::deserialize_seq(other, visitor),
        };
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    fn deserialize_tuple<V: serde::de::Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = match self.value {
            Value::Array(items) => visitor.visit_seq(TrackedSeq {
                items: items.into_iter(),
                index: 0,
                tracker: self.tracker,
            }),
            other => serde::Deserializer::deserialize_tuple(other, len, visitor),
        };
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    fn deserialize_tuple_struct<V: serde::de::Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = match self.value {
            Value::Array(items) => visitor.visit_seq(TrackedSeq {
                items: items.into_iter(),
                index: 0,
                tracker: self.tracker,
            }),
            other => serde::Deserializer::deserialize_tuple_struct(other, name, len, visitor),
        };
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    fn deserialize_map<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = match self.value {
            Value::Object(map) => visitor.visit_map(TrackedMap {
                entries: map.into_iter(),
                next_value: None,
                current_key: None,
                tracker: self.tracker,
            }),
            other => serde::Deserializer::deserialize_map(other, visitor),
        };
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    fn deserialize_struct<V: serde::de::Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = match self.value {
            Value::Object(map) => visitor.visit_map(TrackedMap {
                entries: map.into_iter(),
                next_value: None,
                current_key: None,
                tracker: self.tracker,
            }),
            other => serde::Deserializer::deserialize_struct(other, name, fields, visitor),
        };
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    fn deserialize_enum<V: serde::de::Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let result = match self.value {
            Value::Object(map) if map.len() == 1 => {
                let (variant, value) = map.into_iter().next().expect("checked single entry");
                visitor.visit_enum(TrackedEnum {
                    variant,
                    value,
                    tracker: self.tracker,
                })
            }
            other => serde::Deserializer::deserialize_enum(other, name, variants, visitor),
        };
        if result.is_err() {
            self.tracker.record_failure();
        }
        result
    }

    fn deserialize_ignored_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }
}

struct TrackedMap<'a> {
    entries: serde_json::map::IntoIter,
    next_value: Option<Value>,
    current_key: Option<String>,
    tracker: &'a mut PathTracker,
}

impl<'de> serde::de::MapAccess<'de> for TrackedMap<'_> {
    type Error = serde_json::Error;

    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.current_key = Some(key.clone());
        self.next_value = Some(value);
        let deserializer = serde::de::value::StringDeserializer::<serde_json::Error>::new(key);
        match seed.deserialize(deserializer) {
            Ok(parsed) => Ok(Some(parsed)),
            Err(error) => {
                self.tracker.record_failure();
                Err(error)
            }
        }
    }

    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let value = self.next_value.take().expect("map value follows key");
        let key = self.current_key.take().expect("map key precedes value");
        self.tracker.current.push(PathSegment::Field(key));
        let result = seed.deserialize(TrackedValue {
            value,
            tracker: self.tracker,
        });
        if result.is_err() {
            self.tracker.record_failure();
        }
        self.tracker.current.pop();
        result
    }

    fn size_hint(&self) -> Option<usize> {
        match self.entries.size_hint() {
            (lower, Some(upper)) if lower == upper => Some(lower),
            _ => None,
        }
    }
}

struct TrackedSeq<'a> {
    items: std::vec::IntoIter<Value>,
    index: usize,
    tracker: &'a mut PathTracker,
}

impl<'de> serde::de::SeqAccess<'de> for TrackedSeq<'_> {
    type Error = serde_json::Error;

    fn next_element_seed<T: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        let Some(value) = self.items.next() else {
            return Ok(None);
        };
        let index = self.index;
        self.index += 1;
        self.tracker.current.push(PathSegment::Index(index));
        let result = seed.deserialize(TrackedValue {
            value,
            tracker: self.tracker,
        });
        if result.is_err() {
            self.tracker.record_failure();
        }
        self.tracker.current.pop();
        result.map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        match self.items.size_hint() {
            (lower, Some(upper)) if lower == upper => Some(lower),
            _ => None,
        }
    }
}

struct TrackedEnum<'a> {
    variant: String,
    value: Value,
    tracker: &'a mut PathTracker,
}

impl<'de, 'a> serde::de::EnumAccess<'de> for TrackedEnum<'a> {
    type Error = serde_json::Error;
    type Variant = TrackedVariant<'a>;

    fn variant_seed<V: serde::de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let variant = self.variant.clone();
        let deserializer =
            serde::de::value::StringDeserializer::<serde_json::Error>::new(self.variant);
        let parsed = match seed.deserialize(deserializer) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.tracker.record_failure();
                return Err(error);
            }
        };
        Ok((
            parsed,
            TrackedVariant {
                variant,
                value: self.value,
                tracker: self.tracker,
            },
        ))
    }
}

struct TrackedVariant<'a> {
    variant: String,
    value: Value,
    tracker: &'a mut PathTracker,
}

impl<'de> serde::de::VariantAccess<'de> for TrackedVariant<'_> {
    type Error = serde_json::Error;

    fn unit_variant(self) -> Result<(), Self::Error> {
        serde::Deserialize::deserialize(TrackedValue {
            value: self.value,
            tracker: self.tracker,
        })
    }

    fn newtype_variant_seed<T: serde::de::DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        self.tracker.current.push(PathSegment::Field(self.variant));
        let result = seed.deserialize(TrackedValue {
            value: self.value,
            tracker: self.tracker,
        });
        if result.is_err() {
            self.tracker.record_failure();
        }
        self.tracker.current.pop();
        result
    }

    fn tuple_variant<V: serde::de::Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.tracker.current.push(PathSegment::Field(self.variant));
        let result = serde::Deserializer::deserialize_tuple(
            TrackedValue {
                value: self.value,
                tracker: self.tracker,
            },
            len,
            visitor,
        );
        if result.is_err() {
            self.tracker.record_failure();
        }
        self.tracker.current.pop();
        result
    }

    fn struct_variant<V: serde::de::Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.tracker.current.push(PathSegment::Field(self.variant));
        let result = serde::Deserializer::deserialize_struct(
            TrackedValue {
                value: self.value,
                tracker: self.tracker,
            },
            "",
            fields,
            visitor,
        );
        if result.is_err() {
            self.tracker.record_failure();
        }
        self.tracker.current.pop();
        result
    }
}

fn extract_backticked<'a>(message: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = message.strip_prefix(prefix)?;
    let end = rest.find('`')?;
    Some(&rest[..end])
}

fn is_safe_field_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 64
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'$'))
}

fn format_field_path(segments: &[PathSegment]) -> Option<String> {
    let mut out = String::new();
    for segment in segments {
        match segment {
            PathSegment::Field(name) => {
                if !is_safe_field_segment(name) {
                    return (!out.is_empty()).then_some(out);
                }
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(name);
            }
            PathSegment::Index(index) => {
                out.push('[');
                out.push_str(&index.to_string());
                out.push(']');
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

fn classify_serde_error(
    error: &serde_json::Error,
    mut path: Vec<PathSegment>,
) -> (Option<String>, &'static str) {
    let message = error.to_string();
    let reason = if let Some(field) = extract_backticked(&message, "missing field `") {
        path.push(PathSegment::Field(field.to_owned()));
        "missing_field"
    } else if let Some(field) = extract_backticked(&message, "unknown field `") {
        if is_safe_field_segment(field) {
            path.push(PathSegment::Field(field.to_owned()));
        }
        "unknown_field"
    } else if let Some(field) = extract_backticked(&message, "duplicate field `") {
        path.push(PathSegment::Field(field.to_owned()));
        "duplicate_field"
    } else if message.starts_with("invalid type:") {
        "invalid_type"
    } else if message.starts_with("invalid length ") {
        "invalid_length"
    } else if message.starts_with("unknown variant `") {
        "unknown_variant"
    } else {
        "invalid_value"
    };
    (format_field_path(&path), reason)
}

fn invalid_param_for_connection(
    method: &str,
    bound_writes: Option<bool>,
    field: Option<&str>,
    reason: &'static str,
    message: &str,
) -> RpcError {
    let mut error = RpcError::invalid(message);
    if bound_writes.is_none()
        && let Some(data) = &mut error.data
    {
        data.details
            .insert("method".into(), Value::String(method.to_owned()));
        if let Some(field) = field {
            data.details
                .insert("field".into(), Value::String(field.to_owned()));
        }
        data.details
            .insert("reason".into(), Value::String(reason.to_owned()));
    }
    error
}

fn decode_param<T: serde::de::DeserializeOwned>(
    method: &str,
    value: Value,
    bound_writes: Option<bool>,
) -> Result<T, RpcError> {
    if bound_writes.is_some() {
        return params(value);
    }
    let mut tracker = PathTracker::new();
    T::deserialize(TrackedValue {
        value,
        tracker: &mut tracker,
    })
    .map_err(|error| {
        let (field, reason) = classify_serde_error(&error, tracker.take_path());
        invalid_param_for_connection(
            method,
            bound_writes,
            field.as_deref(),
            reason,
            "Invalid request parameters",
        )
    })
}

fn decode_field_param<T: serde::de::DeserializeOwned>(
    method: &str,
    field: &str,
    value: Value,
    bound_writes: Option<bool>,
) -> Result<T, RpcError> {
    if bound_writes.is_some() {
        return params(value);
    }
    let mut tracker = PathTracker::new();
    tracker.current.push(PathSegment::Field(field.to_owned()));
    T::deserialize(TrackedValue {
        value,
        tracker: &mut tracker,
    })
    .map_err(|error| {
        let (field_path, reason) = classify_serde_error(&error, tracker.take_path());
        invalid_param_for_connection(
            method,
            bound_writes,
            field_path.as_deref(),
            reason,
            "Invalid request parameters",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_checked_denies_disallowed_methods_before_param_deserialization() {
        for (method, writes) in [
            ("session.stop", false),
            ("session.stop", true),
            ("daemon.shutdown", false),
            ("daemon.shutdown", true),
            ("session.submit", false),
        ] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": method,
                "params": { "bad": 123 }
            }))
            .unwrap();
            let (id, error) = decode_checked(&bytes, Some(writes)).unwrap_err();
            assert_eq!(id, Some(RequestId::Number(7.into())), "{method}");
            assert_eq!(error.code, -32601, "{method}: {error:?}");
            assert_eq!(
                error.data.as_ref().map(|data| data.app_error.as_str()),
                Some("unknown_method"),
                "{method}: {error:?}"
            );
        }

        let bytes = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "session.stop",
            "params": { "bad": 123 }
        }))
        .unwrap();
        let (_, error) = decode_checked(&bytes, None).unwrap_err();
        assert_eq!(error.code, -32602, "{error:?}");
        let data = error.data.as_ref().unwrap();
        assert_eq!(data.app_error, "invalid_params");
        assert_eq!(
            data.details.get("method"),
            Some(&serde_json::json!("session.stop"))
        );
        assert_eq!(data.details.get("field"), Some(&serde_json::json!("bad")));
        assert_eq!(
            data.details.get("reason"),
            Some(&serde_json::json!("unknown_field"))
        );
    }

    #[test]
    fn decode_checked_unbound_emits_sanitized_field_diagnostics_without_raw_echo() {
        let missing = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "session.input_lookup",
            "params": { "sessionId": "s1", "branchId": "main" }
        }))
        .unwrap();
        let (_, error) = decode_checked(&missing, None).unwrap_err();
        assert_eq!(error.code, -32602);
        assert_eq!(error.message, "Invalid request parameters");
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.input_lookup",
                "field": "submissionId",
                "reason": "missing_field"
            })
        );

        let nested_missing = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "session.model.update",
            "params": {
                "sessionId": "s1",
                "expectedModel": { "modelId": "alpha", "through": 1 }
            }
        }))
        .unwrap();
        let (_, error) = decode_checked(&nested_missing, None).unwrap_err();
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.model.update",
                "field": "expectedModel.providerId",
                "reason": "missing_field"
            })
        );

        let secret_type = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "session.fork",
            "params": { "sessionId": "s1", "at": "sk-secret-token-value-123" }
        }))
        .unwrap();
        let (_, error) = decode_checked(&secret_type, None).unwrap_err();
        let wire = serde_json::to_string(&error).unwrap();
        assert!(!wire.contains("sk-secret-token-value-123"), "{wire}");
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.fork",
                "field": "at",
                "reason": "invalid_type"
            })
        );

        let secret_value = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "session.create",
            "params": {
                "cwd": "/work",
                "envs": [{ "target": "e2b", "provision": "SECRET_PROVIDER_VALUE" }]
            }
        }))
        .unwrap();
        let (_, error) = decode_checked(&secret_value, None).unwrap_err();
        let wire = serde_json::to_string(&error).unwrap();
        assert!(!wire.contains("SECRET_PROVIDER_VALUE"), "{wire}");
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.create",
                "field": "envs[0]",
                "reason": "invalid_value"
            })
        );

        let secret_uuid = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "session.input_lookup",
            "params": {
                "sessionId": "s1",
                "submissionId": "secret-uuid-token-999"
            }
        }))
        .unwrap();
        let (_, error) = decode_checked(&secret_uuid, None).unwrap_err();
        let wire = serde_json::to_string(&error).unwrap();
        assert!(!wire.contains("secret-uuid-token-999"), "{wire}");
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.input_lookup",
                "field": "submissionId",
                "reason": "invalid_value"
            })
        );

        let secret_variant = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "session.submit",
            "params": { "sessionId": "s1", "mode": "secret-mode-xyz" }
        }))
        .unwrap();
        let (_, error) = decode_checked(&secret_variant, None).unwrap_err();
        let wire = serde_json::to_string(&error).unwrap();
        assert!(!wire.contains("secret-mode-xyz"), "{wire}");
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.submit",
                "field": "mode",
                "reason": "unknown_variant"
            })
        );

        let secret_key = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "session.stop",
            "params": { "Authorization: Bearer sk-secret-key": 1 }
        }))
        .unwrap();
        let (_, error) = decode_checked(&secret_key, None).unwrap_err();
        let wire = serde_json::to_string(&error).unwrap();
        assert!(!wire.contains("sk-secret-key"), "{wire}");
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.stop",
                "reason": "unknown_field"
            })
        );

        let display_tail = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "session.history.display",
            "params": { "sessionId": "s1", "tail": "secret-bool" }
        }))
        .unwrap();
        let (_, error) = decode_checked(&display_tail, None).unwrap_err();
        let wire = serde_json::to_string(&error).unwrap();
        assert!(!wire.contains("secret-bool"), "{wire}");
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.history.display",
                "field": "tail",
                "reason": "invalid_type"
            })
        );
    }

    #[test]
    fn decode_checked_bound_omits_extra_param_diagnostics_on_allowed_methods() {
        for (method, writes, params) in [
            (
                "session.submit",
                true,
                serde_json::json!({ "mode": "secret-mode", "extra": 1 }),
            ),
            (
                "session.history",
                false,
                serde_json::json!({ "limit": "secret-limit" }),
            ),
        ] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 20,
                "method": method,
                "params": params
            }))
            .unwrap();
            let (_, error) = decode_checked(&bytes, Some(writes)).unwrap_err();
            assert_eq!(error.code, -32602, "{method}: {error:?}");
            assert_eq!(
                serde_json::to_value(&error.data).unwrap(),
                serde_json::json!({ "appError": "invalid_params" }),
                "{method}: {error:?}"
            );
        }
    }

    #[test]
    fn exec_stop_decodes_single_and_batch_modes() {
        let single_with_branch = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session.exec.stop",
            "params": { "sessionId": "s1", "branchId": "main", "taskId": "exec_01" }
        }))
        .unwrap();
        let Request {
            call: Call::ExecStop(parsed),
            ..
        } = decode(&single_with_branch).unwrap()
        else {
            panic!("expected ExecStop");
        };
        assert_eq!(parsed.session_id, "s1");
        assert_eq!(parsed.branch_id.as_deref(), Some("main"));
        assert_eq!(parsed.task_id.as_deref(), Some("exec_01"));
        assert!(!parsed.all);

        let single_default_branch = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session.exec.stop",
            "params": { "sessionId": "s1", "taskId": "exec_01" }
        }))
        .unwrap();
        let Request {
            call: Call::ExecStop(parsed),
            ..
        } = decode(&single_default_branch).unwrap()
        else {
            panic!("expected ExecStop");
        };
        assert_eq!(parsed.branch_id, None);
        assert_eq!(parsed.task_id.as_deref(), Some("exec_01"));
        assert!(!parsed.all);

        let batch = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session.exec.stop",
            "params": { "sessionId": "s1", "all": true }
        }))
        .unwrap();
        let Request {
            call: Call::ExecStop(parsed),
            ..
        } = decode(&batch).unwrap()
        else {
            panic!("expected ExecStop");
        };
        assert_eq!(parsed.branch_id, None);
        assert_eq!(parsed.task_id, None);
        assert!(parsed.all);

        let missing_target = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session.exec.stop",
            "params": { "sessionId": "s1" }
        }))
        .unwrap();
        let (_, error) = decode(&missing_target).unwrap_err();
        assert_eq!(error.code, -32602);
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.exec.stop",
                "field": "taskId",
                "reason": "missing_field"
            })
        );

        let conflicting = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "session.exec.stop",
            "params": { "sessionId": "s1", "all": true, "taskId": "exec_01" }
        }))
        .unwrap();
        let (_, error) = decode(&conflicting).unwrap_err();
        assert_eq!(error.code, -32602);
        assert_eq!(
            serde_json::to_value(&error.data).unwrap(),
            serde_json::json!({
                "appError": "invalid_params",
                "method": "session.exec.stop",
                "field": "taskId",
                "reason": "invalid_value"
            })
        );
    }

    #[test]
    fn approval_respond_decodes_with_and_without_reason() {
        let without = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "approval.respond",
            "params": {
                "sessionId": "s1",
                "requestId": "req-1",
                "decision": "deny"
            }
        });
        let Request {
            call: Call::ApprovalRespond(parsed),
            ..
        } = decode(&serde_json::to_vec(&without).unwrap()).unwrap()
        else {
            panic!("expected ApprovalRespond");
        };
        assert_eq!(parsed.branch_id, None);
        assert_eq!(parsed.decision, ApprovalDecision::Deny);
        assert_eq!(parsed.reason, None);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), without["params"]);

        let with = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "approval.respond",
            "params": {
                "sessionId": "s1",
                "branchId": "main",
                "requestId": "req-2",
                "decision": "deny",
                "reason": "do not edit migration files"
            }
        });
        let Request {
            call: Call::ApprovalRespond(parsed),
            ..
        } = decode(&serde_json::to_vec(&with).unwrap()).unwrap()
        else {
            panic!("expected ApprovalRespond");
        };
        assert_eq!(parsed.branch_id.as_deref(), Some("main"));
        assert_eq!(
            parsed.reason.as_deref(),
            Some("do not edit migration files")
        );
        assert_eq!(serde_json::to_value(&parsed).unwrap(), with["params"]);

        for invalid in [
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "approval.respond",
                "params": {
                    "sessionId": "s1",
                    "requestId": "req-3",
                    "decision": "deny",
                    "reason": null
                }
            }),
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "approval.respond",
                "params": {
                    "sessionId": "s1",
                    "requestId": "req-4",
                    "decision": "deny",
                    "extra": true
                }
            }),
        ] {
            assert!(
                decode(&serde_json::to_vec(&invalid).unwrap()).is_err(),
                "accepted {invalid}"
            );
        }
    }
}
