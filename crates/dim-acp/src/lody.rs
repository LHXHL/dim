use crate::commands;
use crate::config::Config;
use crate::projection::tool_id;
use crate::rpc::Rpc;
use agent_client_protocol::{Error, v1::schema as acp, v2::schema as v2};
use dim_agent_types::{
    CollaborationDelivery, CollaborationOutcome, PreferenceUpdate, SessionConfigExpectation,
};
use dim_client::wire::{Event, EventContent};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct Declarations {
    pub(crate) session_title: bool,
    pub(crate) model_capabilities: bool,
    pub(crate) rate_limits: bool,
    pub(crate) goal: bool,
    pub(crate) fork_at_turn: bool,
    pub(crate) usage: bool,
    pub(crate) subagents: bool,
    pub(crate) elicitation: bool,
    pub(crate) history: bool,
    pub(crate) static_history: bool,
    pub(crate) suggestions: bool,
}
impl Declarations {
    pub(crate) fn read(meta: Option<&acp::Meta>) -> Self {
        let lody = meta
            .and_then(|meta| meta.get(crate::protocol::LODY))
            .and_then(Value::as_object);
        let version = |name: &str| {
            lody.and_then(|lody| lody.get(name))
                .and_then(Value::as_object)
                .and_then(|capability| capability.get("version"))
        };
        let declared = lody.is_some();
        Self {
            session_title: declared,
            model_capabilities: declared,
            rate_limits: declared,
            goal: declared,
            fork_at_turn: declared,
            usage: declared && version("usage").is_none_or(|v| v == 1),
            subagents: version("subagentEvents") == Some(&json!(1)),
            elicitation: version("elicitation") == Some(&json!(1))
                || meta
                    .and_then(|meta| meta.get(crate::protocol::ELICITATION))
                    .and_then(Value::as_object)
                    .and_then(|capability| capability.get("version"))
                    == Some(&json!(1)),
            static_history: version("sessionHistory") == Some(&json!(1)),
            history: version("sessionHistory") == Some(&json!(2)),
            suggestions: version(crate::protocol::PROMPT_SUGGESTIONS) == Some(&json!(1)),
        }
    }

    pub(crate) fn read_v2(meta: Option<&v2::Meta>) -> Self {
        let key = |name: &str| format!("{}{name}", crate::protocol::LODY_PREFIX);
        let legacy = meta
            .and_then(|meta| meta.get(crate::protocol::LODY))
            .and_then(Value::as_object);
        let valid = |value: &Value| {
            value
                .as_object()
                .and_then(|capability| capability.get("version"))
                == Some(&json!(1))
        };
        let feature = |top: &str, name: &str, default_in_legacy: bool| {
            if let Some(value) = meta.and_then(|meta| meta.get(&key(top))) {
                return valid(value);
            }
            let Some(lody) = legacy else {
                return false;
            };
            match lody.get(name) {
                Some(value) => valid(value),
                None => default_in_legacy,
            }
        };
        Self {
            session_title: feature(crate::protocol::SESSION_TITLE, "sessionTitle", true),
            model_capabilities: feature(
                crate::protocol::MODEL_CAPABILITIES,
                "modelCapabilities",
                true,
            ),
            rate_limits: feature(crate::protocol::RATE_LIMITS, "rateLimits", true),
            goal: feature(crate::protocol::GOAL, "goal", true),
            fork_at_turn: feature(crate::protocol::FORK_AT_TURN, "forkAtTurn", true),
            usage: feature(crate::protocol::USAGE_V2, "usage", true),
            subagents: false,
            elicitation: feature(crate::protocol::ELICITATION_NAME, "elicitation", false),
            history: false,
            static_history: feature(crate::protocol::SESSION_HISTORY, "sessionHistory", false),
            suggestions: feature(
                crate::protocol::PROMPT_SUGGESTIONS_V2,
                crate::protocol::PROMPT_SUGGESTIONS,
                false,
            ),
        }
    }
}

#[derive(Default)]
pub(crate) struct Controls {
    pub configuration: SessionConfigExpectation,
    pub fork_turn: Option<String>,
    pub goal: Option<Action>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GoalControl {
    pub session_id: String,
    pub action: ActionName,
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ActionName {
    Set,
    Pause,
    Resume,
    Clear,
}

impl ActionName {
    pub fn method(self) -> &'static str {
        match self {
            Self::Set => "session.goal.set",
            Self::Pause => "session.goal.pause",
            Self::Resume => "session.goal.resume",
            Self::Clear => "session.goal.clear",
        }
    }

    pub fn driving(self) -> bool {
        matches!(self, Self::Set | Self::Resume)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Action {
    version: u32,
    pub action: ActionName,
    pub objective: Option<String>,
}

fn parse_goal_control(value: &Value) -> Result<Action, Error> {
    let control: Action =
        serde_json::from_value(value.clone()).map_err(|_| Error::invalid_params())?;
    if control.version != 1
        || match control.action {
            ActionName::Set => control
                .objective
                .as_ref()
                .is_none_or(|text| text.trim().is_empty() || text.chars().count() > 4000),
            _ => value.get("objective").is_some(),
        }
    {
        return Err(Error::invalid_params());
    }
    Ok(control)
}

fn extension_field<'a>(meta: Option<&'a v2::Meta>, top: &str, legacy: &str) -> Option<&'a Value> {
    let meta = meta?;
    let key = format!("{}{top}", crate::protocol::LODY_PREFIX);
    match meta.get(&key) {
        Some(value) => Some(value),
        None => meta
            .get(crate::protocol::LODY)
            .and_then(Value::as_object)
            .and_then(|lody| lody.get(legacy)),
    }
}

pub(crate) fn goal_control_v2(
    meta: Option<&v2::Meta>,
    declared: bool,
    supported: bool,
) -> Result<Option<Action>, Error> {
    if !declared {
        return Ok(None);
    }
    let Some(value) = extension_field(meta, crate::protocol::GOAL_CONTROL, "goalControl") else {
        return Ok(None);
    };
    if !supported {
        return Err(unsupported("goalControl"));
    }
    if !value.is_object() {
        return Err(Error::invalid_params());
    }
    parse_goal_control(value).map(Some)
}

fn parse_fork_turn(value: &Value) -> Result<Option<String>, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Anchor {
        version: u32,
        turn_id: Option<String>,
    }
    let anchor: Anchor =
        serde_json::from_value(value.clone()).map_err(|_| Error::invalid_params())?;
    if anchor.version != 1 || anchor.turn_id.as_ref().is_some_and(String::is_empty) {
        return Err(Error::invalid_params());
    }
    Ok(anchor.turn_id)
}

pub(crate) fn fork_turn_v2(
    meta: Option<&v2::Meta>,
    declared: bool,
) -> Result<Option<String>, Error> {
    if !declared {
        return Ok(None);
    }
    match extension_field(meta, crate::protocol::FORK_AT_TURN, "forkAtTurn") {
        Some(value) if value.is_object() => parse_fork_turn(value),
        Some(_) => Err(Error::invalid_params()),
        None => Ok(None),
    }
}

pub(crate) fn turn_meta_v2(turn: &str) -> acp::Meta {
    let mut meta = crate::protocol::named([(crate::protocol::TURN_ID, json!(turn))]);
    meta.insert(crate::protocol::LODY.to_owned(), json!({"turnId": turn}));
    meta
}

pub(crate) fn controls(method: &str, value: &Value, goals: bool) -> Result<Controls, Error> {
    let Some(lody) = value.get("_meta").and_then(|meta| meta.get("lody")) else {
        return Ok(Controls::default());
    };
    let meta = lody.as_object().ok_or_else(Error::invalid_params)?;
    for field in ["steer", "worktreeProject"] {
        if meta.contains_key(field) {
            return Err(unsupported(field));
        }
    }
    let mut controls = Controls::default();
    if let Some(value) = meta.get("goalControl") {
        if !goals || method != "session/prompt" {
            return Err(unsupported("goalControl"));
        }
        controls.goal = Some(parse_goal_control(value)?);
    }
    if let Some(value) = meta.get("sessionConfig") {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Startup {
            version: u32,
            model_id: Option<String>,
            config_option_values: HashMap<String, OptionValue>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum OptionValue {
            Text(String),
            Boolean(bool),
        }
        let startup: Startup =
            serde_json::from_value(value.clone()).map_err(|_| Error::invalid_params())?;
        if startup.version != 1 {
            return Err(Error::invalid_params());
        }
        if !matches!(
            method,
            "session/new" | "session/load" | "session/resume" | "session/fork"
        ) {
            return Err(unsupported("sessionConfig"));
        }
        if let Some(key) = startup
            .config_option_values
            .keys()
            .find(|key| !matches!(key.as_str(), "model" | "mode" | "effort"))
        {
            return Err(unsupported(&format!(
                "sessionConfig.configOptionValues.{key}"
            )));
        }
        controls.configuration.model_id = match startup.model_id {
            Some(model) => Some(model),
            None => match startup.config_option_values.get("model") {
                Some(OptionValue::Text(model)) => Some(model.clone()),
                Some(OptionValue::Boolean(true | false)) => {
                    return Err(Error::invalid_params());
                }
                None => None,
            },
        };
        if controls
            .configuration
            .model_id
            .as_ref()
            .is_some_and(String::is_empty)
        {
            return Err(Error::invalid_params());
        }
        controls.configuration.permission_preset = match startup.config_option_values.get("mode") {
            Some(OptionValue::Text(mode)) => {
                Some(serde_json::from_value(json!(mode)).map_err(|_| Error::invalid_params())?)
            }
            Some(OptionValue::Boolean(_)) => return Err(Error::invalid_params()),
            None => None,
        };
        controls.configuration.reasoning_effort = match startup.config_option_values.get("effort") {
            Some(OptionValue::Text(effort)) if effort == crate::config::PROVIDER_DEFAULT => {
                Some(PreferenceUpdate::CLEAR)
            }
            Some(OptionValue::Text(effort)) if !effort.trim().is_empty() => {
                Some(PreferenceUpdate::Value(effort.clone()))
            }
            Some(_) => return Err(Error::invalid_params()),
            None => None,
        };
    }
    if let Some(value) = meta.get("forkAtTurn") {
        let turn_id = parse_fork_turn(value)?;
        if method != "session/fork" {
            return Err(unsupported("forkAtTurn"));
        }
        controls.fork_turn = turn_id;
    }
    Ok(controls)
}
pub(crate) fn unsupported(field: &str) -> Error {
    Error::new(-32602, format!("Unsupported Lody control: {field}"))
        .data(json!({"code":"unsupported_control","field":field}))
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    pub(crate) rate_limits: Vec<Limit>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Limit {
    limit_id: String,
    scope: Scope,
    windows: Vec<Window>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Scope {
    provider_id: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    used_percent: f64,
    window_duration_seconds: Option<u64>,
    resets_at_epoch_seconds: Option<u64>,
}

pub(crate) async fn rate_limits(rpc: &Rpc, provider: Option<&str>) -> Result<Snapshot, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Provider {
        provider_id: String,
    }
    let mut providers: Vec<Provider> = rpc.typed("account.providers", json!({})).await?;
    if let Some(provider) = provider {
        providers.retain(|listed| listed.provider_id == provider);
    }
    let mut rate_limits = Vec::new();
    for Provider { provider_id } in providers {
        let Some(report) = commands::usage_report(rpc, &provider_id, None).await? else {
            continue;
        };
        let windows: Vec<Window> = report.windows.iter().filter_map(window).collect();
        if windows.is_empty() {
            continue;
        }
        rate_limits.push(Limit {
            limit_id: provider_id.clone(),
            scope: Scope { provider_id },
            windows,
        });
    }
    Ok(Snapshot { rate_limits })
}

fn window(window: &commands::Window) -> Option<Window> {
    if window.token_cap == 0 {
        return None;
    }
    Some(Window {
        used_percent: ((window.token_used as f64 / window.token_cap as f64) * 100.0)
            .clamp(0.0, 100.0),
        window_duration_seconds: window.duration_hours.checked_mul(3600),
        resets_at_epoch_seconds: window.expires_at.as_deref().and_then(epoch_seconds),
    })
}

fn epoch_seconds(value: &str) -> Option<u64> {
    let at =
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()?;
    u64::try_from(at.unix_timestamp())
        .ok()
        .filter(|seconds| *seconds > 0)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelCapabilities<'a> {
    version: u32,
    models: BTreeMap<String, ModelEfforts<'a>>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelEfforts<'a> {
    effort_values: &'a [String],
}

pub(crate) fn model_capabilities(config: &Config, agent: Option<&str>) -> Option<Value> {
    if agent.is_some_and(|agent| agent.starts_with("external:")) {
        return None;
    }
    let models: BTreeMap<_, _> = config
        .declared_efforts()
        .map(|(id, effort_values)| (id.to_owned(), ModelEfforts { effort_values }))
        .collect();
    if models.is_empty() {
        return None;
    }
    Some(json!({
        "modelCapabilities": ModelCapabilities { version: 1, models }
    }))
}

pub(crate) fn model_capabilities_v2(
    config: &Config,
    agent: Option<&str>,
    declared: bool,
) -> Option<acp::Meta> {
    if !declared || agent.is_some_and(|agent| agent.starts_with("external:")) {
        return None;
    }
    let models: BTreeMap<_, _> = config
        .v2_declared_efforts()
        .map(|(id, effort_values)| (id, ModelEfforts { effort_values }))
        .collect();
    (!models.is_empty()).then(|| {
        crate::protocol::named([(
            crate::protocol::MODEL_CAPABILITIES,
            json!(ModelCapabilities { version: 1, models }),
        )])
    })
}

fn goal_capability() -> Value {
    let actions = ["set", "pause", "resume", "clear"];
    json!({
        "version": 1,
        "actions": actions,
        "controlActions": ["pause", "clear"],
        "promptActions": actions
    })
}

pub(crate) fn capabilities_v2(
    fork: bool,
    declarations: &Declarations,
    session_title: bool,
    rate_limits: bool,
    goals: bool,
) -> Option<acp::Meta> {
    let mut entries = Vec::new();
    if goals {
        entries.push((crate::protocol::GOAL, goal_capability()));
    }
    if declarations.session_title && session_title {
        entries.push((crate::protocol::SESSION_TITLE, json!({"version":1})));
    }
    if declarations.usage {
        entries.push((crate::protocol::USAGE_V2, json!({"version":1})));
    }
    if declarations.fork_at_turn && fork {
        entries.push((crate::protocol::FORK_AT_TURN, json!({"version":1})));
    }
    if declarations.rate_limits && rate_limits {
        entries.push((
            crate::protocol::RATE_LIMITS,
            json!({"version":1,"query":true}),
        ));
    }
    if declarations.static_history {
        entries.push((crate::protocol::SESSION_HISTORY, json!({"version":1})));
    }
    if declarations.suggestions {
        entries.push((crate::protocol::PROMPT_SUGGESTIONS_V2, json!({"version":1})));
    }
    (!entries.is_empty()).then(|| crate::protocol::named(entries))
}

pub(crate) fn capabilities(
    fork: bool,
    declarations: &Declarations,
    session_title: bool,
    rate_limits: bool,
    goals: bool,
) -> Value {
    let mut value = json!({"compaction":{"version":1},"tasks":{"version":1,"background":true},"subagentEvents":{"version":1}});
    if declarations.usage {
        value["usage"] = json!({"version":1});
    }
    if goals {
        value[crate::protocol::GOAL] = goal_capability();
    }
    if session_title {
        value["sessionTitle"] = json!({"version":1});
    }
    if declarations.suggestions {
        value[crate::protocol::PROMPT_SUGGESTIONS] = json!({"version":1});
    }
    if declarations.static_history {
        value["sessionHistory"] = json!({"version":1});
    }
    if declarations.history {
        value["sessionHistory"] = json!({"version":2});
    }
    if fork {
        value["forkAtTurn"] = json!({"version":1});
    }
    if rate_limits {
        value["rateLimits"] = json!({"version":1,"query":true});
    }
    value
}

pub(crate) fn elicitation_meta(custom_answer_for: Option<&str>, v2: bool) -> acp::Meta {
    let elicitation = match custom_answer_for {
        Some(question) => json!({"version":1,"customAnswerFor":question}),
        None => json!({"version":1}),
    };
    if v2 {
        return acp::Meta::from_iter([(crate::protocol::ELICITATION.to_owned(), elicitation)]);
    }
    crate::protocol::lody(json!({"elicitation": elicitation}))
}

pub(crate) fn title_source(source: Option<&str>) -> Option<&'static str> {
    match source? {
        "auto" => Some("generated"),
        "manual" => Some("explicit"),
        _ => None,
    }
}

pub(crate) fn title_source_meta(source: Option<&str>) -> acp::Meta {
    crate::protocol::named([(
        crate::protocol::TITLE_SOURCE,
        source.map_or(Value::Null, |source| json!(source)),
    )])
}

const SESSION_TITLE_SETTINGS_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) async fn announces_session_title(rpc: &Rpc, declared: bool) -> bool {
    if !declared || !rpc.supports("settings.read") {
        return false;
    }
    let settings = match tokio::time::timeout(
        SESSION_TITLE_SETTINGS_TIMEOUT,
        rpc.call(
            "settings.read",
            json!({"source":"session-title","scope":"user"}),
        ),
    )
    .await
    {
        Ok(Ok(settings)) => settings,
        _ => return false,
    };
    settings.pointer("/document/enabled") == Some(&Value::Bool(true))
}

struct Run {
    id: String,
    parent_tool: String,
    description: String,
    started: f64,
    state: &'static str,
    ended: Option<f64>,
    summary: Option<String>,
    reason: Option<(&'static str, String)>,
    incomplete: bool,
}
impl Run {
    fn terminal(&self) -> bool {
        !matches!(self.state, "pending" | "running")
    }
    fn event(&self, session: &str) -> Value {
        let mut snapshot = json!({"state":self.state,"parentToolCallId":self.parent_tool,"description":self.description,"startedAtEpochSeconds":self.started,"support":{"stream":[],"progress":false,"outputRead":"none","cancel":false}});
        if let Some(ended) = self.ended {
            snapshot["endedAtEpochSeconds"] = json!(ended);
        }
        if let Some(summary) = &self.summary {
            snapshot["summary"] = json!(summary);
        }
        if let Some((code, message)) = &self.reason {
            snapshot["reason"] = json!({"code":code,"message":message});
        }
        if self.incomplete {
            snapshot["outputIncomplete"] = json!(true);
        }
        json!({"version":1,"sessionId":session,"runId":self.id,"type":"snapshot","snapshot":snapshot})
    }
}
pub(crate) struct Subagents {
    activation: String,
    runs: HashMap<String, Run>,
    through: u64,
}
impl Default for Subagents {
    fn default() -> Self {
        Self {
            activation: uuid::Uuid::new_v4().to_string(),
            runs: HashMap::new(),
            through: 0,
        }
    }
}
impl Subagents {
    pub(crate) fn enter_branch(&mut self) {
        self.through = 0;
    }

    pub(crate) fn pending(
        &mut self,
        session: &str,
        branch: &str,
        request: &dim_agent_types::PendingDelegation,
    ) -> Value {
        let run = Run {
            id: json!([self.activation, request.event_id]).to_string(),
            parent_tool: tool_id(
                branch,
                &request.request.request_id,
                &request.request.call_id,
            ),
            description: request.request.prompt.chars().take(4096).collect(),
            started: request.started_at as f64 / 1000.,
            state: if request.delivery.is_some() {
                "running"
            } else {
                "pending"
            },
            ended: None,
            summary: None,
            reason: None,
            incomplete: false,
        };
        let snapshot = run.event(session);
        self.runs.insert(request.event_id.clone(), run);
        snapshot
    }

    pub(crate) fn event(&mut self, session: &str, branch: &str, event: &Event) -> Vec<Value> {
        let mut output = Vec::new();
        if event.sequence <= self.through {
            return output;
        }
        self.through = event.sequence;
        match &event.content {
            EventContent::CollaborationRequest(data) => {
                if self.runs.contains_key(&event.id) {
                    return output;
                }
                let run = Run {
                    id: json!([self.activation, event.id]).to_string(),
                    parent_tool: tool_id(branch, &data.request_id, &data.call_id),
                    description: data.prompt.chars().take(4096).collect(),
                    started: event.create_at as f64 / 1000.,
                    state: "pending",
                    ended: None,
                    summary: None,
                    reason: None,
                    incomplete: false,
                };
                output.push(run.event(session));
                self.runs.insert(event.id.clone(), run);
            }
            EventContent::CollaborationDelivered(data) => {
                if let Some(run) = self.runs.get_mut(&data.op_event_id)
                    && !run.terminal()
                {
                    match &data.delivery {
                        CollaborationDelivery::Ok { .. } => run.state = "running",
                        CollaborationDelivery::Error { .. } => {
                            run.state = "failed";
                            run.ended = Some(event.create_at as f64 / 1000.);
                            run.reason = Some(("error", "Delegation delivery failed".into()));
                        }
                    }
                    output.push(run.event(session));
                }
            }
            EventContent::CollaborationResult(data) => {
                if let Some(run) = self.runs.get_mut(&data.request_event_id)
                    && !run.terminal()
                {
                    match &data.outcome {
                        CollaborationOutcome::Completed => run.state = "completed",
                        CollaborationOutcome::Failed { reason } => {
                            run.state = "failed";
                            run.reason = Some(("error", reason.clone()));
                        }
                        CollaborationOutcome::Cancelled { reason } => {
                            run.state = "cancelled";
                            run.reason = Some(("cancelled", reason.clone()));
                        }
                    }
                    run.ended = Some(event.create_at as f64 / 1000.);
                    run.summary = Some(data.text.chars().take(4096).collect());
                    output.push(run.event(session));
                }
            }
            _ => {}
        }
        output
    }
    pub(crate) fn disconnected(&mut self, session: &str) -> Vec<Value> {
        let mut output = Vec::new();
        for run in self.runs.values_mut().filter(|run| !run.terminal()) {
            run.state = "unknown";
            run.incomplete = true;
            run.reason = Some(("disconnected", "Native observation was interrupted".into()));
            output.push(run.event(session));
        }
        *self = Self::default();
        output
    }
}

fn goal_snapshot(read: &dim_agent_types::GoalRead) -> Value {
    use dim_agent_types::GoalViewStatus::*;
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Snapshot<'a> {
        objective: &'a str,
        status: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_reason: Option<&'a str>,
    }
    let snapshot = read.goal.as_ref().map(|view| {
        let (status, last_reason) = match &view.status {
            Active => ("active", Option::None),
            Completed => ("complete", Option::None),
            Blocked => ("blocked", Option::None),
            Paused(reason) => ("paused", Some(reason.as_str())),
            None => ("paused", Option::None),
        };
        Snapshot {
            objective: &view.objective,
            status,
            last_reason,
        }
    });
    json!(snapshot)
}

pub(crate) fn goal(read: &dim_agent_types::GoalRead) -> Value {
    json!({(crate::protocol::GOAL): goal_snapshot(read)})
}

pub(crate) fn goal_update(read: &dim_agent_types::GoalRead) -> acp::SessionUpdate {
    acp::SessionUpdate::SessionInfoUpdate(
        acp::SessionInfoUpdate::new().meta(crate::protocol::lody(goal(read))),
    )
}

pub(crate) fn goal_update_v2(read: Option<&dim_agent_types::GoalRead>) -> v2::SessionUpdate {
    let snapshot = read.map_or(Value::Null, goal_snapshot);
    v2::SessionUpdate::SessionInfoUpdate(
        v2::SessionInfoUpdate::new()
            .meta(crate::protocol::named([(crate::protocol::GOAL, snapshot)])),
    )
}

impl crate::outbox::Outbox {
    pub(crate) fn suggestion(
        &self,
        cx: &agent_client_protocol::ConnectionTo<agent_client_protocol::Client>,
        session_id: &str,
        source_turn_id: &str,
        text: Option<String>,
    ) -> Result<(), Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Suggestion<'a> {
            session_id: &'a str,
            source_turn_id: &'a str,
            result: Prediction,
        }
        #[derive(Serialize)]
        #[serde(tag = "type", rename_all = "lowercase")]
        enum Prediction {
            Completed { text: Option<String> },
        }
        let params = Suggestion {
            session_id,
            source_turn_id,
            result: Prediction::Completed { text },
        };
        self.notify(
            cx,
            "_lody/session/prompt_suggestion",
            serde_json::to_value(params).map_err(|_| Error::internal_error())?,
        )
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelUsage {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_creation_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_output_tokens: Option<u64>,
    #[serde(rename = "costUSD", skip_serializing_if = "Option::is_none")]
    cost_usd: Option<f64>,
}

impl ModelUsage {
    fn split(usage: &dim_agent_types::Usage) -> Option<Self> {
        let read = usage.cache_read_tokens?;
        let write = usage.cache_write_tokens.unwrap_or_default();
        let reasoning = usage.reasoning_tokens.unwrap_or_default();
        if [
            usage.prompt_tokens,
            usage.completion_tokens,
            usage.total_tokens,
            read,
            write,
            reasoning,
        ]
        .into_iter()
        .any(|n| {
            n.fract() != 0.0 || !(0.0..=dim_agent_types::JS_MAX_SAFE_INTEGER as f64).contains(&n)
        }) {
            return None;
        }
        Some(Self {
            input_tokens: (usage.prompt_tokens as u64).checked_sub(read as u64 + write as u64)?,
            output_tokens: (usage.completion_tokens as u64).checked_sub(reasoning as u64)?,
            cache_read_input_tokens: read as u64,
            cache_creation_input_tokens: usage.cache_write_tokens.map(|n| n as u64),
            reasoning_output_tokens: usage.reasoning_tokens.map(|n| n as u64),
            cost_usd: usage.cost.filter(|cost| {
                cost.is_finite()
                    && *cost >= 0.0
                    && usage
                        .currency
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case("USD"))
            }),
        })
    }

    fn plus(self, next: Self) -> Option<Self> {
        let detail = |a: Option<u64>, b: Option<u64>| {
            a.or(b)
                .map(|_| a.unwrap_or_default() + b.unwrap_or_default())
        };
        let total = Self {
            input_tokens: self.input_tokens + next.input_tokens,
            output_tokens: self.output_tokens + next.output_tokens,
            cache_read_input_tokens: self.cache_read_input_tokens + next.cache_read_input_tokens,
            cache_creation_input_tokens: detail(
                self.cache_creation_input_tokens,
                next.cache_creation_input_tokens,
            ),
            reasoning_output_tokens: detail(
                self.reasoning_output_tokens,
                next.reasoning_output_tokens,
            ),
            cost_usd: self
                .cost_usd
                .zip(next.cost_usd)
                .map(|(a, b)| a + b)
                .filter(|n| n.is_finite()),
        };
        [
            total.input_tokens,
            total.output_tokens,
            total.cache_read_input_tokens,
            total.cache_creation_input_tokens.unwrap_or_default(),
            total.reasoning_output_tokens.unwrap_or_default(),
        ]
        .into_iter()
        .all(|n| n <= dim_agent_types::JS_MAX_SAFE_INTEGER)
        .then_some(total)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageSnapshot<'a> {
    usage: ModelUsage,
    model_usage: &'a BTreeMap<String, ModelUsage>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageUpdate<'a> {
    session_id: &'a str,
    #[serde(flatten)]
    snapshot: UsageSnapshot<'a>,
    delta: UsageSnapshot<'a>,
    #[serde(rename = "_meta")]
    meta: UsageMeta<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum UsageMeta<'a> {
    V1 {
        lody: UsageScopeMeta<'a>,
    },
    V2 {
        #[serde(rename = "ai.lody/usage_scope_id")]
        usage_scope_id: &'a str,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageScopeMeta<'a> {
    usage_scope_id: &'a str,
}

struct PendingUsage {
    turn: String,
    request: String,
    key: String,
    usage: ModelUsage,
}

#[derive(Default)]
struct BranchUsage {
    through: u64,
    pending: Option<PendingUsage>,
}

pub(crate) struct UsageScope {
    v2: bool,
    id: String,
    branches: HashMap<String, BranchUsage>,
    totals: BTreeMap<String, ModelUsage>,
}

impl UsageScope {
    pub(crate) fn new(v2: bool) -> Self {
        Self {
            v2,
            id: uuid::Uuid::new_v4().to_string(),
            branches: HashMap::new(),
            totals: BTreeMap::new(),
        }
    }

    pub(crate) fn resume(
        &mut self,
        directory: Option<dim_client::wire::BranchDirectory>,
        branch: &str,
        through: u64,
    ) {
        for state in self.branches.values_mut() {
            state.pending = None;
        }
        for entry in directory.into_iter().flat_map(|d| d.branches) {
            if entry.branch_id != branch {
                let state = self.branches.entry(entry.branch_id).or_default();
                state.through = state.through.max(entry.head);
            }
        }
        let state = self.branches.entry(branch.to_owned()).or_default();
        state.through = state.through.max(through);
    }

    pub(crate) fn event(&mut self, notice: &dim_client::wire::EventNotice) -> Option<Value> {
        let state = self.branches.entry(notice.branch_id.clone()).or_default();
        if notice.event.sequence <= state.through {
            return None;
        }
        state.through = notice.event.sequence;
        match &notice.event.content {
            EventContent::ModelUsage(data) => {
                state.pending = notice
                    .usage_source
                    .as_ref()
                    .filter(|s| s.checked)
                    .and_then(|s| {
                        Some(PendingUsage {
                            turn: data.turn_id.clone(),
                            request: data.request_id.clone(),
                            key: crate::config::v2_value(&s.provider_id, &s.model_id),
                            usage: ModelUsage::split(&data.usage)?,
                        })
                    });
                return None;
            }
            EventContent::ModelStart(_) | EventContent::BranchEnd(_) => {
                state.pending = None;
                return None;
            }
            EventContent::ModelEnd(data)
                if state
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.turn == data.turn_id && p.request == data.request_id) => {}
            EventContent::TurnEnd(data)
                if state
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.turn == data.turn_id) => {}
            _ => return None,
        }
        let PendingUsage { key, usage, .. } = state.pending.take()?;
        let total = match self.totals.get(&key) {
            Some(previous) => previous.plus(usage)?,
            None => usage,
        };
        self.totals.insert(key.clone(), total);
        Some(
            serde_json::to_value(UsageUpdate {
                session_id: &notice.session_id,
                snapshot: UsageSnapshot {
                    usage,
                    model_usage: &self.totals,
                },
                delta: UsageSnapshot {
                    usage,
                    model_usage: &BTreeMap::from([(key, usage)]),
                },
                meta: if self.v2 {
                    UsageMeta::V2 {
                        usage_scope_id: &self.id,
                    }
                } else {
                    UsageMeta::V1 {
                        lody: UsageScopeMeta {
                            usage_scope_id: &self.id,
                        },
                    }
                },
            })
            .expect("usage contains only finite numbers and string keys"),
        )
    }
}
