use super::{AgentIndex, HostConfigResult, RpcError, Session, UpdateHostConfig, sha256_hex};
use crate::storage::LaunchKeyLookup;
use dim_agent_capabilities::host_config::{self, Snapshot, UpdateError};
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
) -> Result<Snapshot, RpcError> {
    let mut state = host_config::get(session).map_err(runtime_error)?;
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
    Ok(state)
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
    let snapshot = read(index, session, None, None).await?;
    let config = session.config();
    let effective = instructions.then(|| snapshot.effective_instructions(config));
    let selected = if skills { config.skills.clone() } else { None };
    Ok(reply(snapshot, effective, selected))
}

pub(super) async fn update(
    index: &AgentIndex,
    session: &Session,
    params: UpdateHostConfig,
    negotiated: bool,
) -> Result<HostConfigResult, RpcError> {
    if params.tools.is_none()
        && params.append_system_prompt.is_none()
        && params.project_instructions.is_none()
        && params.user_instructions.is_none()
    {
        return Err(RpcError::invalid(
            "specify tools, appendSystemPrompt, projectInstructions or userInstructions",
        ));
    }
    if params.previous_append_system_prompt.is_some() && params.append_system_prompt.is_none() {
        return Err(RpcError::invalid(
            "previousAppendSystemPrompt requires appendSystemPrompt",
        ));
    }
    let current = read(
        index,
        session,
        params.previous_append_system_prompt.as_deref(),
        Some(params.expected_version),
    )
    .await?;
    let config = session.config();
    host_config::update(
        session,
        current,
        params.expected_version,
        host_config::Patch {
            tools: params.tools,
            append_system_prompt: params.append_system_prompt,
            project_instructions: params.project_instructions,
            user_instructions: params.user_instructions,
        },
    )
    .await
    .map(|snapshot| {
        let instructions = negotiated.then(|| snapshot.effective_instructions(config));
        reply(snapshot, instructions, None)
    })
    .map_err(|error| match error {
        UpdateError::Conflict { current } => conflict(current),
        UpdateError::Runtime(error) => runtime_error(error),
    })
}
