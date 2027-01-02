use super::{AgentIndex, SESSION_NAMESPACE};
use crate::connection::{configuration_outcome, port_error};
use crate::protocol::BranchCursor;
use dim_agent_capabilities::{
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params, reply},
    model_provider::service::ResolveRequest,
    prompt::sources as prompt_sources,
    timeline_tree::TimelineTree,
};
use dim_agent_runtime::{
    LineCall, Names, PromptSourceTarget, QueryOutput, QueryPick, Session, SessionConfig,
    SessionScope, TimelineQueryScope,
};
use dim_agent_types::{
    AgentEvent, EventKind, ModelSelection, PromptScope, SessionConfigExpectation,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) async fn check_configuration(
    session: &Session,
    initial: &SessionConfig,
    line: &BranchCursor,
    expected: &SessionConfigExpectation,
    read_error: fn(dim_agent_runtime::AgentError) -> RpcError,
) -> Result<(), RpcError> {
    let mismatch = |field| {
        RpcError::app(
            -32602,
            "session_config_mismatch",
            format!("Session configuration differs: {field}"),
        )
    };
    let tree = session
        .session_service::<TimelineTree>()
        .map_err(read_error)?;
    if expected.model_id.is_some() || expected.reasoning_effort.is_some() {
        let model = tree
            .adopted_configuration(line.branch_id.clone(), Some(line.sequence))
            .await
            .map_err(read_error)?
            .configuration;
        let (id, config, metadata, snapshot) = match &model {
            Some(model) => (
                &model.model_id,
                &model.config,
                &model.metadata,
                &model.capability_snapshot,
            ),
            None => (
                &initial.model.model_id,
                &initial.model.config,
                &initial.model.metadata,
                &initial.model.capability_snapshot,
            ),
        };
        if expected
            .model_id
            .as_ref()
            .is_some_and(|expected| expected != id)
        {
            return Err(mismatch("modelId"));
        }
        if let Some(expected) = &expected.reasoning_effort {
            let actual =
                crate::provider::adopted_selection_preferences(config.as_ref(), metadata.as_ref())
                    .and_then(|preferences| preferences.reasoning_effort);
            let declared;
            let expected = match expected {
                dim_agent_types::PreferenceUpdate::Value(value) => Some(value),
                dim_agent_types::PreferenceUpdate::Clear(_) => {
                    declared = crate::provider::declared_reasoning_effort(
                        snapshot.as_ref(),
                        metadata.as_ref(),
                    );
                    declared.as_ref()
                }
            };
            if actual.as_ref() != expected {
                return Err(mismatch("reasoningEffort"));
            }
        }
    }
    if let Some(expected) = expected.permission_preset {
        let event = published_permission_change(&tree, line)
            .await
            .map_err(read_error)?;
        let actual = match event.as_deref().map(|event| &event.kind) {
            Some(EventKind::PermissionChanged(changed)) => changed.policy.preset,
            _ => initial.permission_policy.preset,
        };
        if expected != actual {
            return Err(mismatch("permissionPreset"));
        }
    }
    Ok(())
}

async fn published_permission_change(
    tree: &TimelineTree,
    line: &BranchCursor,
) -> dim_agent_runtime::Result<Option<Arc<AgentEvent>>> {
    let reply = tree
        .read(
            line.branch_id.clone(),
            super::fork::one_event(
                TimelineQueryScope::Chain,
                line.sequence,
                super::fork::in_field("kind", &["permission/changed"]),
                QueryPick::Last,
            ),
        )
        .await?;
    let QueryOutput::Events { events } = reply.result else {
        unreachable!("event selection returns events")
    };
    Ok(events.into_iter().next().map(|row| row.event))
}

pub(crate) struct AgentsSessionPlugin {
    index: Key<AgentIndex>,
    tree: Key<TimelineTree>,
    scope: Key<SessionScope>,
    methods: Key<SessionMethods>,
}
impl AgentsSessionPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            index: names.key()?,
            tree: names.key()?,
            scope: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for AgentsSessionPlugin {
    fn name(&self) -> &str {
        "AgentsSession"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.index.erase(),
            self.tree.erase(),
            self.scope.erase(),
            self.methods.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let index = ctx.require_at(&self.index)?;
            let tree = ctx.require_at(&self.tree)?;
            let scope = ctx.require_at(&self.scope)?;
            let methods = ctx.require_at(&self.methods)?;
            SessionMethods::register_handler(
                &methods,
                ctx,
                SESSION_NAMESPACE,
                vec![
                    MethodDecl::new("session.agent.update", true, Interruption::Report),
                    MethodDecl::new("session.agent.get", false, Interruption::Report),
                ],
                Arc::new(move |call, cancel, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let index = index.clone();
                    let tree = tree.clone();
                    let scope = scope.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "session.agent.get" => configured_agent(&tree, value).await,
                            _ => adopt_profile(index, tree, scope, value, cancel).await,
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

async fn configured_agent(tree: &TimelineTree, value: Value) -> Result<Value, RpcError> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Params {
        #[serde(rename = "sessionId")]
        _session_id: String,
        branch_id: String,
    }
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Answer {
        #[serde(skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    }
    let Params { branch_id, .. } = params(value)?;
    if tree
        .line(branch_id.clone())
        .is_ok_and(|entry| entry.state != dim_agent_runtime::BranchDirectoryState::Open)
    {
        return Err(RpcError::from(dim_agent_runtime::AgentError::BranchEnded(
            branch_id,
        )));
    }
    let agent_id = tree
        .adopted_configuration(branch_id.clone(), None)
        .await?
        .configuration
        .and_then(|configuration| configuration.metadata)
        .and_then(|metadata| metadata.agent_id);
    reply(Answer { agent_id })
}

async fn adopt_profile(
    index: Arc<AgentIndex>,
    tree: Arc<TimelineTree>,
    scope: Arc<SessionScope>,
    value: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Params {
        #[serde(rename = "sessionId")]
        _session_id: String,
        #[serde(default)]
        branch_id: Option<String>,
        agent_id: String,
    }
    let Params {
        branch_id,
        agent_id,
        ..
    } = params(value)?;
    let branch_id = match branch_id {
        Some(branch_id) => branch_id,
        None => tree.directory().default,
    };
    if branch_id.is_empty() {
        return Err(RpcError::invalid("branchId must not be empty"));
    }
    let _line = tree.line(branch_id.clone())?;
    let _update = index.model_update(&scope.session_id()).await;
    let profile = index
        .host(Some(&agent_id))
        .ok_or_else(crate::protocol::agent_unknown)?
        .profile();
    let model = match profile.model {
        Some(target) if index.selects_models() => Some(
            index
                .provider_service()
                .ok_or_else(RpcError::reloading)?
                .resolve(ResolveRequest {
                    explicit: Some(target),
                    cwd: None,
                    reasoning_effort: None,
                })
                .await
                .map_err(port_error)?,
        ),
        Some(target) => Some(ModelSelection {
            provider_id: target.provider_id,
            model_id: target.model_id,
            capability_snapshot: None,
            config: None,
            metadata: None,
        }),
        None => tree
            .adopted_configuration(branch_id.clone(), None)
            .await?
            .configuration
            .map(|configuration| ModelSelection {
                provider_id: configuration.provider_id,
                model_id: configuration.model_id,
                capability_snapshot: configuration.capability_snapshot,
                config: configuration.config,
                metadata: configuration.metadata,
            }),
    };
    let model = model.map(|selection| {
        let mut metadata = selection.metadata.unwrap_or_default();
        metadata.agent_id = Some(agent_id);
        ModelSelection {
            metadata: Some(metadata),
            ..selection
        }
    });
    let prompt_scope = PromptScope::Branch {
        timeline: branch_id.clone(),
    };
    let target = PromptSourceTarget {
        source: prompt_sources::SESSION.into(),
        scope: prompt_scope.clone(),
    };
    let entry = prompt_sources::session_entry(profile.system_prompt, prompt_scope);
    let adoption = async {
        if cancel.is_cancelled() {
            return Err(RpcError::interrupted());
        }
        let reply = scope
            .line_call(LineCall::new(
                branch_id.clone(),
                "prompt",
                "configure",
                vec![
                    serde_json::to_value(dim_agent_capabilities::prompt::PromptConfigure {
                        model,
                        sources: vec![dim_agent_capabilities::prompt::PromptSourceAdoption {
                            target,
                            entry,
                            version: None,
                        }],
                        reload: Vec::new(),
                    })
                    .expect("a prompt configure is data"),
                ],
            ))
            .await
            .map_err(RpcError::from)?;
        serde_json::from_value::<dim_agent_runtime::ConfigureOutcome>(reply.unwrap_or_default())
            .map_err(|error| RpcError::app(-32603, "configure", error.to_string()))
    };
    tokio::select! {
        result = adoption => reply(json!({"outcome": configuration_outcome(result?)?})),
        _ = cancel.cancelled() => Err(RpcError::interrupted()),
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum PreviewModel {
    Initial(ModelSelection),
    Adopted(dim_agent_types::ModelConfiguration),
}

pub(crate) fn configured_selection(model: dim_agent_types::ModelConfiguration) -> ModelSelection {
    ModelSelection {
        provider_id: model.provider_id,
        model_id: model.model_id,
        capability_snapshot: model.capability_snapshot,
        config: model.config,
        metadata: model.metadata,
    }
}

impl AgentIndex {
    pub(crate) async fn preview_configuration(
        self: &Arc<Self>,
        id: &str,
        expected: &std::path::Path,
    ) -> std::result::Result<
        (String, PreviewModel, dim_agent_types::PermissionPolicy),
        super::AcquireSessionError,
    > {
        use super::ThreadTargetLifecycle;
        use dim_agent_capabilities::timeline_tree::read;
        use dim_agent_runtime::AgentError;
        let (host, slot) = self.require_owned_slot_checked(id).await?;
        let gate = slot.gate.clone();
        let target = self.observe_slot(id, slot);
        let _gate;
        let state = match target.lifecycle() {
            ThreadTargetLifecycle::Unloaded => {
                _gate = gate.lock().await;
                target.lifecycle()
            }
            state => state,
        };
        let loaded = match state {
            ThreadTargetLifecycle::Closed | ThreadTargetLifecycle::Deleted => {
                return Err(AgentError::Closed(id.into()).into());
            }
            ThreadTargetLifecycle::Live(session) => Some(session),
            ThreadTargetLifecycle::Unloaded => None,
        };
        let store = || {
            self.session_store()
                .ok_or_else(|| AgentError::Closed(id.into()))
        };
        let stored;
        let config = if let Some(session) = &loaded {
            session.config()
        } else {
            stored = store()?
                .session_config(id)
                .await?
                .ok_or_else(|| AgentError::Storage(format!("unknown session {id}")))?;
            &stored
        };
        let member = self.member_environment(id, config).await?;
        let inherited = member
            .as_ref()
            .map(|member| crate::environment::session::inherited_from_state(config, &member.state));
        super::check_expected_cwd(
            super::effective_attach_cwd(config, inherited.as_ref()),
            expected,
        )
        .await?;
        let initial = config.permission_policy.clone();
        let (adopted, policy) = if let Some(session) = &loaded {
            let branch = super::session_tree::default_line(session)?;
            read::published_configuration(session.line(&branch)?.timeline(), initial).await?
        } else {
            read::stored_configuration(
                self.admission_ctx().clone(),
                store()?.timeline_store(),
                id,
                initial,
            )
            .await?
        };
        Ok((
            host.agent_id.clone(),
            adopted.map_or_else(
                || PreviewModel::Initial(config.model.clone()),
                PreviewModel::Adopted,
            ),
            policy,
        ))
    }
}
