use super::{
    AgentIndex, BasePromptResult, BasePromptTextVersion, HostConfigResult, RpcError, Session,
    UpdateHostConfig, sha256_hex,
};
use crate::storage::LaunchKeyLookup;
use dim_agent_capabilities::host_config::{
    self, BasePromptError, BasePromptState, Snapshot, UpdateError,
};
use dim_agent_runtime::AgentError;
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
struct Fingerprint {
    entry: String,
    system_prompt_sha256: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    append_system_prompt_sha256: Option<String>,
}

fn verified_suffix<'a>(
    system: &'a str,
    record: &Fingerprint,
    previous: Option<&'a str>,
) -> Option<&'a str> {
    let digest = record.append_system_prompt_sha256.as_ref()?;
    let separators = system
        .as_bytes()
        .windows(2)
        .enumerate()
        .filter_map(|(index, pair)| (pair == b"\n\n").then_some(index));
    if let Some(base) = &record.system_prompt_sha256 {
        if *base == sha256_hex("") {
            return (sha256_hex(system) == *digest).then_some(system);
        }
        let mut prefix = Sha256::new();
        let mut hashed = 0;
        for index in separators {
            prefix.update(&system.as_bytes()[hashed..index]);
            hashed = index;
            if format!("{:x}", prefix.clone().finalize()) == *base {
                let suffix = &system[index + 2..];
                return (sha256_hex(suffix) == *digest).then_some(suffix);
            }
        }
        return None;
    }
    if let Some(previous) = previous {
        return (sha256_hex(previous) == *digest).then_some(previous);
    }
    if sha256_hex(system) == *digest {
        return Some(system);
    }
    let mut remaining = system.len();
    for index in separators.rev() {
        let suffix = &system[index + 2..];
        remaining = remaining.checked_sub(suffix.len())?;
        if sha256_hex(suffix) == *digest {
            return Some(suffix);
        }
    }
    None
}

fn conflict(current: u64) -> RpcError {
    RpcError::app(
        -32000,
        "host_config_conflict",
        UpdateError::Conflict { current }.to_string(),
    )
}

fn runtime_error(error: AgentError) -> RpcError {
    match error {
        AgentError::Closed(_) | AgentError::Reloading(_) => RpcError::reloading(),
        AgentError::InvalidInput(message) => RpcError::invalid(message),
        other => other.into(),
    }
}

async fn read(
    index: &AgentIndex,
    session: &Session,
    previous: Option<&str>,
    expected: Option<u64>,
) -> Result<host_config::HostConfigView, RpcError> {
    let mut view = host_config::get_view(session).map_err(runtime_error)?;
    let state = &mut view.0;
    if expected.is_some_and(|version| version != state.version) {
        return Err(conflict(state.version));
    }
    if state.settings.append_system_prompt.is_none() {
        let fingerprint = match index.session_store() {
            Some(store) => store
                .launch_key(LaunchKeyLookup::PublishedSession(session.id().to_owned()))
                .await?
                .map(|record| record.fingerprint),
            None => None,
        };
        let config = session.config();
        if let Some(record) = fingerprint
            .as_deref()
            .and_then(|value| serde_json::from_str::<Fingerprint>(value).ok())
            .filter(|record| record.entry == "session.create")
        {
            if record.append_system_prompt_sha256.is_none() {
                state.verify_creation(config, None).map_err(runtime_error)?;
            } else if let Some(append) = verified_suffix(&config.system_prompt, &record, previous) {
                state
                    .verify_creation(config, Some(append))
                    .map_err(runtime_error)?;
            }
        }
    }
    if let Some(previous) = previous
        && state.settings.append_system_prompt.as_deref() != Some(previous)
    {
        return Err(RpcError::invalid(
            "previousAppendSystemPrompt does not match",
        ));
    }
    Ok(view)
}

fn reply(
    snapshot: Snapshot,
    instructions: Option<dim_agent_runtime::InstructionSources>,
    skills: Option<Vec<String>>,
) -> HostConfigResult {
    HostConfigResult {
        version: snapshot.version,
        tools: snapshot.settings.tools,
        append_system_prompt: snapshot.settings.append_system_prompt,
        project_instructions: instructions.map(|m| m.project_instructions),
        user_instructions: instructions.map(|m| m.user_instructions),
        skills,
    }
}

pub(super) async fn get(
    index: &AgentIndex,
    session: &Session,
    instructions: bool,
    skills: bool,
) -> Result<HostConfigResult, RpcError> {
    let view = read(index, session, None, None).await?;
    let config = session.config();
    let effective = instructions.then_some(view.1);
    let selected = skills
        .then(|| view.0.effective_skills(config).map(<[String]>::to_vec))
        .flatten();
    Ok(reply(view.0, effective, selected))
}

pub(super) async fn update(
    index: &AgentIndex,
    session: &Session,
    params: UpdateHostConfig,
    negotiated: bool,
    skills_negotiated: bool,
) -> Result<HostConfigResult, RpcError> {
    if params.tools.is_none()
        && params.append_system_prompt.is_none()
        && params.project_instructions.is_none()
        && params.user_instructions.is_none()
        && params.skills.is_none()
    {
        return Err(RpcError::invalid(
            "specify tools, appendSystemPrompt, projectInstructions, userInstructions or skills",
        ));
    }
    if params.previous_append_system_prompt.is_some() && params.append_system_prompt.is_none() {
        return Err(RpcError::invalid(
            "previousAppendSystemPrompt requires appendSystemPrompt",
        ));
    }
    if let Some(skills) = &params.skills {
        crate::agents::validate_skill_names(skills).map_err(RpcError::invalid)?;
    }
    let current = read(
        index,
        session,
        params.previous_append_system_prompt.as_deref(),
        Some(params.expected_version),
    )
    .await?;
    let (snapshot, instructions) = host_config::update_view(
        session,
        current.0,
        params.expected_version,
        host_config::Patch {
            tools: params.tools,
            append_system_prompt: params.append_system_prompt,
            project_instructions: params.project_instructions,
            user_instructions: params.user_instructions,
            skills: params.skills,
        },
    )
    .await
    .map_err(|error| match error {
        UpdateError::Conflict { current } => conflict(current),
        UpdateError::Runtime(error) => runtime_error(error),
    })?;
    let instructions = negotiated.then_some(instructions);
    let skills = skills_negotiated
        .then(|| {
            snapshot
                .effective_skills(session.config())
                .map(<[String]>::to_vec)
        })
        .flatten();
    Ok(reply(snapshot, instructions, skills))
}

fn base_prompt_text(text: host_config::BasePromptText) -> BasePromptTextVersion {
    BasePromptTextVersion {
        version: text.version,
        adopted_version: text.adopted_version,
    }
}

fn base_prompt_state(state: BasePromptState, outcome: Option<&'static str>) -> BasePromptResult {
    BasePromptResult {
        outcome,
        base: base_prompt_text(state.base),
        skills: state.skills.map(base_prompt_text),
    }
}

fn base_prompt_error(error: BasePromptError) -> RpcError {
    match error {
        BasePromptError::Settings { message } => RpcError::app(-32000, "settings_failed", message),
        BasePromptError::Runtime(AgentError::Cancelled(message)) => {
            RpcError::app(-32000, "operation_cancelled", message)
        }
        BasePromptError::Runtime(error) => runtime_error(error),
    }
}

fn base_prompt_unavailable() -> RpcError {
    RpcError::app(
        -32000,
        "unsupported",
        "This Session has no built-in base prompt",
    )
}

pub(super) async fn base_prompt_get(session: &Session) -> Result<BasePromptResult, RpcError> {
    let state = host_config::base_prompt_get(session)
        .await
        .map_err(base_prompt_error)?
        .ok_or_else(base_prompt_unavailable)?;
    Ok(base_prompt_state(state, None))
}

pub(super) async fn base_prompt_refresh(session: &Session) -> Result<BasePromptResult, RpcError> {
    let Some((written, state)) = host_config::base_prompt_refresh(session)
        .await
        .map_err(base_prompt_error)?
    else {
        return Err(base_prompt_unavailable());
    };
    let outcome = if written { "adopted" } else { "unchanged" };
    Ok(base_prompt_state(state, Some(outcome)))
}
