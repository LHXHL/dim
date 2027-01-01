use agent_client_protocol::{Error, v1::schema as acp};
use serde_json::{Value, json};

pub(crate) const PROMPT_SUGGESTIONS: &str = "promptSuggestions";
pub(crate) const GOAL: &str = "goal";
pub(crate) const LODY: &str = "lody";
pub(crate) const TERMINAL_AUTH: &str = "terminal-auth";
pub(crate) const ELICITATION: &str = "ai.lody/elicitation";
pub(crate) const LODY_PREFIX: &str = "ai.lody/";
pub(crate) const MODEL_CAPABILITIES: &str = "model_capabilities";
pub(crate) const PROMPT_SUGGESTIONS_V2: &str = "prompt_suggestions";
pub(crate) const RATE_LIMITS: &str = "rate_limits";
pub(crate) const SESSION_HISTORY: &str = "session_history";
pub(crate) const SESSION_TITLE: &str = "session_title";
pub(crate) const TITLE_SOURCE: &str = "title_source";
pub(crate) const USAGE_V2: &str = "usage";
pub(crate) const ELICITATION_NAME: &str = "elicitation";
pub(crate) const GOAL_CONTROL: &str = "goal_control";
pub(crate) const FORK_AT_TURN: &str = "fork_at_turn";
pub(crate) const TURN_ID: &str = "turn_id";

pub(crate) fn lody(value: Value) -> acp::Meta {
    acp::Meta::from_iter([(LODY.to_owned(), value)])
}

pub(crate) fn named(entries: impl IntoIterator<Item = (&'static str, Value)>) -> acp::Meta {
    entries
        .into_iter()
        .map(|(name, value)| (format!("{LODY_PREFIX}{name}"), value))
        .collect()
}

pub(crate) fn dim(value: Value) -> acp::Meta {
    acp::Meta::from_iter([("dim".to_owned(), value)])
}

pub(crate) fn terminal_auth(capabilities: &acp::ClientCapabilities) -> bool {
    capabilities.auth.terminal
        || capabilities
            .meta
            .as_ref()
            .and_then(|meta| meta.get(TERMINAL_AUTH))
            == Some(&json!(true))
}

pub(crate) fn session_not_found(id: impl Into<String>) -> Error {
    acp::Error::resource_not_found(Some(id.into())).into()
}

pub(crate) fn unsupported_content() -> Error {
    Error::new(-32001, "Unsupported prompt content").data(json!({"code":"unsupported_content"}))
}
