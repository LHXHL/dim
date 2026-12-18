use crate::{
    config::CodeModeConfig,
    discovery::delegated_fingerprint,
    interpreter::run_program,
    process::{CodeModeSlots, CodeModeSlotsError},
};
use dim_agent_capabilities::{
    context_block,
    host::ToolExecutionContext,
    tool_executor::ToolExecutor,
    tool_registry::{
        ToolModeChanged, ToolRegistry, ToolSourcesView, is_contributed, project_delegated,
        tool_mode_changes,
    },
};
use dim_agent_runtime::{
    AgentError, BRANCH_GROUP, BranchLifecycle, BranchOpening, BranchPhase, Dispatcher, Names,
    OpeningKind, PublicService, QueryFilter, QueryOperand, QueryOutput, QueryPage, QueryPick,
    QuerySelect, QuerySpec, QueryValue, SESSION_GROUP, Timeline, TimelineQuery, TimelineQueryScope,
};
use dim_agent_types::{
    EventDraft, EventKind, InputMessageData, InputMode, ModelConfiguration, ToolMode, ToolResult,
};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use std::{
    num::NonZeroU64,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Notify;
use tokio_util::task::TaskTracker;

const TOOLS_STATE_SOURCE: &str = "dim/codemode/tools";
const TOOLS_CHANGED_BODY: &str = "Code Mode available tools changed; you need to query/refetch tool info via codemode before calling them.";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunProgram {
    pub outer_call_id: String,
    pub code: String,
    pub context: ToolExecutionContext,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum CodeModeError {
    #[error("{message}")]
    InvalidInput { message: String },
    #[error("{message}")]
    Closed { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    Runtime { message: String },
}

impl From<CodeModeSlotsError> for CodeModeError {
    fn from(error: CodeModeSlotsError) -> Self {
        match error {
            CodeModeSlotsError::Closed { message } => Self::Closed { message },
            CodeModeSlotsError::Cancelled { message } => Self::Cancelled { message },
            CodeModeSlotsError::WorkFailed { message, .. } => Self::Runtime { message },
        }
    }
}

#[derive(Clone)]
pub struct CodeModeLine {
    executor: Arc<ToolExecutor>,
    slots: Arc<CodeModeSlots>,
    config: Arc<CodeModeConfig>,
}

#[rutis::service(name = "codeModeLine")]
impl CodeModeLine {
    pub async fn run(&self, request: RunProgram) -> Result<ToolResult, CodeModeError> {
        if request.outer_call_id.trim().is_empty() {
            return Err(CodeModeError::InvalidInput {
                message: "outerCallId must not be empty".into(),
            });
        }
        if request.code.is_empty() {
            return Err(CodeModeError::InvalidInput {
                message: "code must not be empty".into(),
            });
        }
        if request.code.len() > self.config.max_code_bytes {
            return Err(CodeModeError::InvalidInput {
                message: format!(
                    "Code Mode program exceeds the {} byte code limit",
                    self.config.max_code_bytes
                ),
            });
        }
        if request.context.turn_id.trim().is_empty()
            || request.context.request_id.trim().is_empty()
            || request.context.branch_id.trim().is_empty()
        {
            return Err(CodeModeError::InvalidInput {
                message: "context identifiers must not be empty".into(),
            });
        }
        let cancel = self
            .executor
            .batch_cancel(&request.context)
            .unwrap_or_default();
        let executor = self.executor.clone();
        let config = self.config.clone();
        let RunProgram {
            outer_call_id,
            code,
            context,
        } = request;
        CodeModeSlots::run_typed(&self.slots, cancel, move |run_cancel| async move {
            run_program(executor, config, outer_call_id, code, context, run_cancel).await
        })
        .await
        .map_err(CodeModeError::from)?
    }
}

impl PublicService for CodeModeLine {}

#[derive(Clone)]
struct WatchState {
    mode: ToolMode,
    fingerprint: [u8; 32],
    notice_active: bool,
}

fn state_key(branch_id: &str) -> String {
    format!("state:{TOOLS_STATE_SOURCE}:branch:{branch_id}")
}

fn changed_input(branch_id: &str) -> InputMessageData {
    InputMessageData {
        blocks: vec![context_block::raw(
            format!("<dim-state source=\"{TOOLS_STATE_SOURCE}\">{TOOLS_CHANGED_BODY}</dim-state>"),
            Some(state_key(branch_id)),
        )],
        mode: Some(InputMode::Append),
        ..InputMessageData::default()
    }
}

fn cleared_input(branch_id: &str) -> InputMessageData {
    InputMessageData {
        blocks: vec![context_block::retire(
            format!("<dim-state source=\"{TOOLS_STATE_SOURCE}\" cleared=\"true\"></dim-state>"),
            state_key(branch_id),
        )],
        mode: Some(InputMode::Append),
        ..InputMessageData::default()
    }
}

struct PriorNotice {
    active: bool,
    sequence: u64,
}

async fn last_codemode_call_sequence(
    timeline: &Timeline,
) -> dim_agent_runtime::Result<Option<u64>> {
    let reply = timeline
        .query(TimelineQuery {
            scope: TimelineQueryScope::Branch,
            from: None,
            through: Some(timeline.sequence()),
            include_publishing: false,
            query: QuerySpec {
                filter: Some(QueryFilter::In {
                    value: QueryOperand::Field {
                        path: "kind".into(),
                    },
                    values: vec!["model/call".into()],
                }),
                select: QuerySelect::Fields {
                    fields: vec!["position.sequence".into(), "data.request.tools".into()],
                },
                group_by: vec![],
                pick: Some(QueryPick::Last),
                order_by: vec![],
            },
            page: Some(QueryPage {
                limit: NonZeroU64::MIN,
                after: None,
            }),
        })
        .await?;
    let QueryOutput::Rows { rows } = reply.result else {
        unreachable!("field selection returns rows")
    };
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let [QueryValue::Value { value: seq }, tools] =
        <[_; 2]>::try_from(row.values).expect("model call query selects sequence and tools")
    else {
        return Ok(None);
    };
    let Some(sequence) = seq.as_u64() else {
        return Ok(None);
    };
    let had_codemode = match tools {
        QueryValue::Value { value } => value.as_array().is_some_and(|tools| {
            tools
                .iter()
                .any(|tool| tool.get("name").and_then(|name| name.as_str()) == Some("codemode"))
        }),
        _ => false,
    };
    Ok(had_codemode.then_some(sequence))
}

enum PriorConfigured {
    Declared([u8; 32]),
    ContributedOnly,
}

async fn prior_configured(
    timeline: &Timeline,
    through: u64,
) -> dim_agent_runtime::Result<Option<PriorConfigured>> {
    let reply = timeline
        .query(TimelineQuery {
            scope: TimelineQueryScope::Chain,
            from: None,
            through: Some(through),
            include_publishing: false,
            query: QuerySpec {
                filter: Some(QueryFilter::In {
                    value: QueryOperand::Field {
                        path: "kind".into(),
                    },
                    values: vec!["context/configured".into()],
                }),
                select: QuerySelect::Fields {
                    fields: vec!["data.settings".into()],
                },
                group_by: vec![],
                pick: Some(QueryPick::Last),
                order_by: vec![],
            },
            page: Some(QueryPage {
                limit: NonZeroU64::MIN,
                after: None,
            }),
        })
        .await?;
    let QueryOutput::Rows { rows } = reply.result else {
        unreachable!("field selection returns rows")
    };
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let [QueryValue::Value { value }] = <[_; 1]>::try_from(row.values).expect("one settings field")
    else {
        unreachable!("configuration has settings")
    };
    let configuration: ModelConfiguration =
        serde_json::from_value(value).expect("settings follow their event contract");
    Ok(Some(match configuration.tools {
        Some(tools) => {
            let delegated = project_delegated(ToolMode::Codemode, &tools);
            PriorConfigured::Declared(delegated_fingerprint(&delegated))
        }
        None => PriorConfigured::ContributedOnly,
    }))
}

async fn prior_notice_state(
    timeline: &Timeline,
    branch_id: &str,
) -> dim_agent_runtime::Result<PriorNotice> {
    let key = state_key(branch_id);
    let reply = timeline
        .query(TimelineQuery {
            scope: TimelineQueryScope::Branch,
            from: None,
            through: Some(timeline.sequence()),
            include_publishing: false,
            query: QuerySpec {
                filter: Some(QueryFilter::And {
                    conditions: vec![
                        QueryFilter::In {
                            value: QueryOperand::Field {
                                path: "kind".into(),
                            },
                            values: vec!["input/message".into()],
                        },
                        QueryFilter::Any {
                            field: "data.blocks".into(),
                            condition: Box::new(QueryFilter::In {
                                value: QueryOperand::Element { path: "key".into() },
                                values: vec![key.clone().into()],
                            }),
                        },
                    ],
                }),
                select: QuerySelect::Fields {
                    fields: vec![
                        "position.sequence".into(),
                        "data.blocks[].key".into(),
                        "data.blocks[].retire".into(),
                    ],
                },
                group_by: vec![],
                pick: Some(QueryPick::Last),
                order_by: vec![],
            },
            page: Some(QueryPage {
                limit: NonZeroU64::MIN,
                after: None,
            }),
        })
        .await?;
    let QueryOutput::Rows { rows } = reply.result else {
        unreachable!("field selection returns rows")
    };
    let Some(row) = rows.first() else {
        return Ok(PriorNotice {
            active: false,
            sequence: 0,
        });
    };
    let [
        QueryValue::Value { value: seq },
        QueryValue::Elements { values: keys },
        QueryValue::Elements { values: retires },
    ] = row.values.as_slice()
    else {
        unreachable!("input block projections retain array positions")
    };
    let sequence = seq.as_u64().unwrap_or(0);
    for (found, retire) in keys.iter().zip(retires).rev() {
        let matched =
            matches!(found, QueryValue::Value { value } if value.as_str() == Some(key.as_str()));
        if matched {
            return Ok(PriorNotice {
                active: !matches!(
                    retire,
                    QueryValue::Value {
                        value: serde_json::Value::Bool(true)
                    }
                ),
                sequence,
            });
        }
    }
    Ok(PriorNotice {
        active: false,
        sequence: 0,
    })
}

async fn append_dispatched(
    timeline: &Timeline,
    dispatcher: &Dispatcher,
    data: InputMessageData,
) -> dim_agent_runtime::Result<()> {
    let event = timeline.append(EventDraft::from(EventKind::InputMessage(data)))?;
    dispatcher
        .reached(event.sequence)
        .await
        .map_err(AgentError::from)?;
    Ok(())
}

async fn reconcile_initial(
    registry: &ToolRegistry,
    timeline: &Timeline,
    dispatcher: &Dispatcher,
    branch_id: &str,
    is_child: bool,
    wait_dispatch: bool,
) -> WatchState {
    let prior_notice = prior_notice_state(timeline, branch_id)
        .await
        .unwrap_or(PriorNotice {
            active: false,
            sequence: 0,
        });
    let current_mode = registry.effective_mode();
    let declarations = registry.declarations();
    let current_fp = delegated_fingerprint(&project_delegated(current_mode, &declarations.tools));
    let has_non_contributed = declarations
        .sources
        .iter()
        .any(|source| !is_contributed(&source.key));
    let mut notice_active = prior_notice.active;

    if !is_child && current_mode == ToolMode::Codemode {
        let call_seq = last_codemode_call_sequence(timeline).await.ok().flatten();
        if let Some(call_seq) = call_seq {
            let prior = prior_configured(timeline, call_seq).await.ok().flatten();
            let changed = match prior {
                Some(PriorConfigured::Declared(fp)) => fp != current_fp,
                Some(PriorConfigured::ContributedOnly) => has_non_contributed,
                None => false,
            };
            let already_notified = prior_notice.active && prior_notice.sequence > call_seq;
            if changed && !already_notified {
                let input = changed_input(branch_id);
                let written = if wait_dispatch {
                    append_dispatched(timeline, dispatcher, input).await
                } else {
                    timeline
                        .append(EventDraft::from(EventKind::InputMessage(input)))
                        .map(|_| ())
                };
                match written {
                    Ok(()) => notice_active = true,
                    Err(error) => {
                        tracing::warn!(%error, "codemode tool change state was not appended");
                    }
                }
            }
        }
    } else if current_mode != ToolMode::Codemode && prior_notice.active {
        let input = cleared_input(branch_id);
        let written = if wait_dispatch {
            append_dispatched(timeline, dispatcher, input).await
        } else {
            timeline
                .append(EventDraft::from(EventKind::InputMessage(input)))
                .map(|_| ())
        };
        match written {
            Ok(()) => notice_active = false,
            Err(error) => {
                tracing::warn!(%error, "codemode tool state retirement was not appended");
            }
        }
    }

    WatchState {
        mode: current_mode,
        fingerprint: current_fp,
        notice_active,
    }
}

pub struct CodeModeBranchPlugin {
    session: InstanceId,
    executor: Key<ToolExecutor>,
    slots: Key<CodeModeSlots>,
    registry: Key<ToolRegistry>,
    sources: Key<ToolSourcesView>,
    timeline: Key<Timeline>,
    phase: Key<BranchLifecycle>,
    opening: Key<BranchOpening>,
    dispatcher: Key<Dispatcher>,
    line: Key<CodeModeLine>,
    config: Arc<CodeModeConfig>,
}

impl CodeModeBranchPlugin {
    pub(crate) fn with_config(
        names: &Names<'_>,
        config: Arc<CodeModeConfig>,
    ) -> Result<Self, Error> {
        Ok(Self {
            session: names.instance(SESSION_GROUP)?,
            executor: names.key()?,
            slots: names.key()?,
            registry: names.key()?,
            sources: names.key()?,
            timeline: names.key()?,
            phase: names.key()?,
            opening: Key::of().instance(names.instance(BRANCH_GROUP)?),
            dispatcher: names.key()?,
            line: names.key()?,
            config,
        })
    }
}

impl DynPlugin for CodeModeBranchPlugin {
    fn name(&self) -> &str {
        "CodeModeBranch"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.executor.erase(),
            self.slots.erase(),
            self.registry.erase(),
            self.sources.erase(),
            self.timeline.erase(),
            self.phase.erase(),
            self.opening.erase(),
            self.dispatcher.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let executor = ctx.require_at(&self.executor)?;
            let slots = ctx.require_at(&self.slots)?;
            let registry = ctx.require_at(&self.registry)?;
            let sources = ctx.require_at(&self.sources)?;
            let timeline = ctx.require_at(&self.timeline)?;
            let phase = ctx.require_at(&self.phase)?;
            let opening = ctx.require_at(&self.opening)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let branch_id = phase.identity().branch_id;
            let lifecycle = ctx.cancellation_token();
            let tasks = TaskTracker::new();
            let initial = Arc::new(Mutex::new(None::<WatchState>));

            if phase.phase() == BranchPhase::Loading {
                let registry = registry.clone();
                let timeline = timeline.clone();
                let dispatcher = dispatcher.clone();
                let branch_id = branch_id.clone();
                let lifecycle = lifecycle.clone();
                let initial = initial.clone();
                let registered = opening.admit_with(Box::new(move |kind| {
                    Box::pin(async move {
                        if lifecycle.is_cancelled() {
                            return Ok(());
                        }
                        let state = reconcile_initial(
                            &registry,
                            &timeline,
                            &dispatcher,
                            &branch_id,
                            kind == OpeningKind::Child,
                            true,
                        )
                        .await;
                        *initial.lock().unwrap() = Some(state);
                        Ok(())
                    })
                }));
                if let Err(error) = registered {
                    tracing::warn!(%error, "codemode opening hook was refused");
                }
            }

            let wake = Arc::new(Notify::new());
            let mode_wake = wake.clone();
            ctx.listen::<ToolModeChanged>()
                .name(tool_mode_changes(self.session))
                .on(move |_, _| {
                    mode_wake.notify_one();
                    async { Ok(None) }
                })?;
            let observe_wake = wake.clone();
            let observe_ctx = ctx.clone();
            let observe_phase = phase.clone();
            let observe_cancel = lifecycle.clone();
            tasks.spawn(async move {
                tokio::select! {
                    _ = observe_cancel.cancelled() => return,
                    active = observe_phase.activated() => if !active { return },
                }
                let first = Arc::new(AtomicBool::new(true));
                let observing = sources.observe(&observe_ctx, move |_| {
                    let wake = observe_wake.clone();
                    let emit = !first.swap(false, Ordering::Relaxed);
                    Box::pin(async move {
                        if emit {
                            wake.notify_one();
                        }
                        Ok(())
                    })
                });
                tokio::select! {
                    _ = observe_cancel.cancelled() => {}
                    _ = observe_phase.closing() => {}
                    _ = observing => {}
                }
            });

            let watch_phase = phase.clone();
            let watch_cancel = lifecycle.clone();
            tasks.spawn(async move {
                tokio::select! {
                    _ = watch_cancel.cancelled() => return,
                    active = watch_phase.activated() => if !active { return },
                }
                let seed = initial.lock().unwrap().clone();
                let mut state = match seed {
                    Some(state) => state,
                    None => {
                        reconcile_initial(
                            &registry,
                            &timeline,
                            &dispatcher,
                            &branch_id,
                            false,
                            false,
                        )
                        .await
                    }
                };
                loop {
                    let current_mode = registry.effective_mode();
                    let current_fp = delegated_fingerprint(&registry.delegated_declarations());
                    if current_mode == ToolMode::Codemode {
                        if state.mode != ToolMode::Codemode {
                            state.mode = ToolMode::Codemode;
                            state.fingerprint = current_fp;
                        } else if state.fingerprint != current_fp {
                            if watch_cancel.is_cancelled()
                                || watch_phase.phase() >= BranchPhase::Closing
                            {
                                return;
                            }
                            match timeline.append(EventDraft::from(EventKind::InputMessage(
                                changed_input(&branch_id),
                            ))) {
                                Ok(_) => {
                                    state.fingerprint = current_fp;
                                    state.notice_active = true;
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        %error,
                                        "codemode tool change state was not appended"
                                    );
                                }
                            }
                        }
                    } else {
                        state.mode = current_mode;
                        state.fingerprint = current_fp;
                        if state.notice_active {
                            if watch_cancel.is_cancelled()
                                || watch_phase.phase() >= BranchPhase::Closing
                            {
                                return;
                            }
                            match timeline.append(EventDraft::from(EventKind::InputMessage(
                                cleared_input(&branch_id),
                            ))) {
                                Ok(_) => state.notice_active = false,
                                Err(error) => {
                                    tracing::warn!(
                                        %error,
                                        "codemode tool state retirement was not appended"
                                    );
                                }
                            }
                        }
                    }
                    tokio::select! {
                        _ = watch_cancel.cancelled() => return,
                        _ = watch_phase.closing() => return,
                        _ = wake.notified() => {}
                    }
                }
            });

            ctx.effect(move || async move {
                tasks.close();
                tasks.wait().await;
                Ok(())
            })?;

            let line = Arc::new(CodeModeLine {
                executor,
                slots,
                config: self.config.clone(),
            });
            ctx.provide_at(self.line.clone(), line)?;
            Ok(Effect::Done)
        })
    }
}
