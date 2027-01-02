use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dim_agent_capabilities::agent_loop::narrative::{self, Person};
use dim_agent_capabilities::environment::{
    MountTarget, parse_env_service_name, provide_targeted_marked_service,
};
use dim_agent_capabilities::model_provider::service::{
    ProviderService, ResolveRequest, RetainStartupRequest,
};
use dim_agent_capabilities::timeline_tree::TimelineTree;
use dim_agent_runtime::{AgentError, CollaborationRole, Names};
use dim_agent_types::{CollaborationMessageMode, InputMode, InputWithdrawData, ToolContent};
use rutis::Ctx;
use rutis::host::diagnostics::{ServiceChange, ServiceChanged};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberView, Key, TypeKey};
use rutis_bridge::session::{HostDispatch, call_service, host_key};
use tokio_util::sync::CancellationToken;

use crate::agents::{AgentIndex, SessionUse, Sessions};
use crate::protocol::{PROTOCOL_VERSION, SessionOrigin};

use super::members::{
    CollaborationMembers, EXTERNAL_AGENT_KIND, MemberCall, MemberCatalogEntry, MemberError,
    MemberParticipant, MemberReply, MemberStatus, SERVICE_COLLABORATION_MEMBER,
};
use super::{
    CollaborationDirectory, InputFate, format_agent_message, input_fate, line_call, line_input,
    line_read, line_status, outcome, stop_member_turn,
};

pub struct PeerMemberService {
    index: Arc<AgentIndex>,
    sessions: Arc<Sessions>,
    directory: Arc<CollaborationDirectory>,
    closing: CancellationToken,
}

impl PeerMemberService {
    fn new(
        index: Arc<AgentIndex>,
        sessions: Arc<Sessions>,
        directory: Arc<CollaborationDirectory>,
        closing: CancellationToken,
    ) -> Self {
        Self {
            index,
            sessions,
            directory,
            closing,
        }
    }

    async fn acquire_member(
        &self,
        leader_session_id: &str,
        agent_id: &str,
        session_id: &str,
    ) -> Result<SessionUse, MemberError> {
        let Some(bound_agent_id) = self
            .directory
            .peer_member_agent(leader_session_id, session_id)
        else {
            return Err(MemberError::MemberNotFound {
                message: format!("remote session {session_id} is not a member of this leader"),
            });
        };
        if bound_agent_id != agent_id {
            return Err(MemberError::MemberNotFound {
                message: format!("remote session {session_id} does not belong to agent {agent_id}"),
            });
        }
        let usage =
            self.index
                .acquire(session_id)
                .await
                .map_err(|_| MemberError::MemberClosed {
                    message: format!("remote session {session_id} is closed"),
                })?;
        if usage.host.agent_id != agent_id {
            return Err(MemberError::MemberNotFound {
                message: format!("remote session {session_id} does not belong to agent {agent_id}"),
            });
        }
        let config = usage.session.config();
        if config.collaboration_role != CollaborationRole::Member || config.interactive {
            return Err(MemberError::MemberNotFound {
                message: format!("remote session {session_id} is not a collaboration member"),
            });
        }
        Ok(usage)
    }

    async fn handle_catalog(&self) -> Result<MemberReply, MemberError> {
        let mut agents = Vec::new();
        for host in self.index.hosts() {
            if host.owner.is_some() {
                continue;
            }
            let profile = host.profile();
            agents.push(MemberCatalogEntry {
                agent_id: host.agent_id.clone(),
                name: profile.name.clone(),
                description: profile.description.clone(),
                profile: profile.into(),
            });
        }
        Ok(MemberReply::Catalog { agents })
    }

    async fn handle_members(&self, leader_session_id: &str) -> Result<MemberReply, MemberError> {
        let entries = self.directory.peer_members_for_leader(leader_session_id);
        let mut members = Vec::with_capacity(entries.len());
        for (agent_id, session_id) in entries {
            let (name, status) = match self.index.session(&session_id) {
                Some((host, session)) if !session.is_closing() => {
                    let working = match crate::agents::session_tree::default_line(&session) {
                        Ok(line) => line_status(self.sessions.as_ref(), &session, &line)
                            .await
                            .is_some_and(|state| state.running),
                        Err(_) => false,
                    };
                    (
                        host.profile().name,
                        if working {
                            MemberStatus::Working
                        } else {
                            MemberStatus::Idle
                        },
                    )
                }
                _ => (
                    self.index
                        .host(Some(&agent_id))
                        .map(|host| host.profile().name)
                        .unwrap_or_default(),
                    if self.index.session_available(&session_id) {
                        MemberStatus::Idle
                    } else {
                        MemberStatus::Closed
                    },
                ),
            };
            members.push(MemberParticipant {
                agent_id,
                session_id,
                name,
                status,
            });
        }
        Ok(MemberReply::Members { members })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "member start request carries distinct collaboration inputs"
    )]
    async fn handle_start(
        &self,
        leader_session_id: String,
        request_id: String,
        agent_id: String,
        existing_session_id: Option<String>,
        cwd: String,
        sender_agent_id: String,
        sender_name: String,
        prompt: String,
    ) -> Result<MemberReply, MemberError> {
        let (usage, resolved_agent_id, created_new) =
            match existing_session_id {
                Some(sid) => {
                    let usage = self
                        .acquire_member(&leader_session_id, &agent_id, &sid)
                        .await?;
                    let line = crate::agents::session_tree::default_line(&usage.session).map_err(
                        |_| MemberError::MemberClosed {
                            message: format!("remote session {sid} has no active branch"),
                        },
                    )?;
                    if line_status(self.sessions.as_ref(), &usage.session, &line)
                        .await
                        .is_some_and(|state| state.running)
                    {
                        return Err(MemberError::Busy {
                            message: "remote member is already running a task".into(),
                        });
                    }
                    let resolved = usage.host.agent_id.clone();
                    (usage, resolved, false)
                }
                None => {
                    let host = self
                        .index
                        .host(Some(&agent_id))
                        .filter(|host| host.owner.is_none())
                        .ok_or_else(|| MemberError::AgentNotFound {
                            message: format!("remote agent {agent_id:?} is not available"),
                        })?;
                    let profile = host.profile();
                    let mut config =
                        crate::agents::session_config(&profile, self.index.session_defaults());
                    config.collaboration_role = CollaborationRole::Member;
                    config.interactive = false;
                    config.cwd = if !cwd.is_empty() && Path::new(&cwd).is_dir() {
                        cwd
                    } else {
                        self.index.session_defaults().cwd.clone()
                    };
                    if self.index.selects_models() {
                        let provider = self.index.provider_service().ok_or_else(|| {
                            MemberError::Unavailable {
                                message: "remote model provider is reloading".into(),
                            }
                        })?;
                        config.model = provider
                            .resolve(ResolveRequest {
                                explicit: profile.model.clone(),
                                cwd: Some(config.cwd.clone()),
                                reasoning_effort: None,
                            })
                            .await
                            .map_err(|error| MemberError::Failed {
                                message: error.to_string(),
                            })?;
                    }
                    let session = self
                        .index
                        .create_session(
                            &host,
                            config,
                            PROTOCOL_VERSION,
                            None,
                            SessionOrigin::Internal,
                            None,
                        )
                        .await
                        .map_err(|error| MemberError::Failed {
                            message: error.to_string(),
                        })?;
                    let sid = session.id().to_owned();
                    if session
                        .config()
                        .model
                        .metadata
                        .as_ref()
                        .and_then(|metadata| metadata.startup.as_ref())
                        .is_some_and(|startup| startup.connection.is_some())
                    {
                        let retained = match host.ctx.get::<ProviderService>() {
                            Some(provider) => provider
                                .retain_startup(RetainStartupRequest {
                                    session_id: sid.clone(),
                                    generation: session.instance().ok().map(|id| id.to_string()),
                                    model: session.config().model.clone(),
                                })
                                .await
                                .map_err(|error| error.to_string()),
                            None => Err("startup connection provider is unavailable".to_owned()),
                        };
                        if let Err(message) = retained {
                            drop(session);
                            let _ = self.index.delete(&sid).await;
                            return Err(MemberError::Failed { message });
                        }
                    }
                    drop(session);
                    let usage = match self.index.acquire(&sid).await {
                        Ok(usage) => usage,
                        Err(_) => {
                            let _ = self.index.delete(&sid).await;
                            return Err(MemberError::MemberClosed {
                                message: format!("remote session {sid} closed during startup"),
                            });
                        }
                    };
                    (usage, host.agent_id.clone(), true)
                }
            };
        let sid = usage.session.id().to_owned();
        let mut input = format_agent_message(
            &sender_agent_id,
            &leader_session_id,
            &sender_name,
            "your team leader, assigned you this work",
            &prompt,
            InputMode::Queue,
        );
        input.submission_id = Some(request_id);
        let written = match crate::agents::session_tree::default_line(&usage.session) {
            Ok(line) => line_input(self.sessions.as_ref(), &usage.session, &line, input)
                .await
                .map_err(|error| MemberError::Failed {
                    message: error.to_string(),
                }),
            Err(_) => Err(MemberError::MemberClosed {
                message: "remote session branch is unavailable".into(),
            }),
        };
        let written = match written {
            Ok(written) => written,
            Err(error) => {
                drop(usage);
                if created_new {
                    let _ = self.index.delete(&sid).await;
                }
                return Err(error);
            }
        };
        if created_new {
            self.directory.record_peer_member(
                leader_session_id,
                sid.clone(),
                resolved_agent_id.clone(),
            );
        }
        Ok(MemberReply::Started {
            agent_id: resolved_agent_id,
            session_id: sid,
            input_id: written.id.clone(),
        })
    }

    async fn handle_wait(
        &self,
        leader_session_id: String,
        agent_id: String,
        session_id: String,
        input_id: String,
    ) -> Result<MemberReply, MemberError> {
        let usage = self
            .acquire_member(&leader_session_id, &agent_id, &session_id)
            .await?;
        let line = crate::agents::session_tree::default_line(&usage.session).map_err(|_| {
            MemberError::MemberClosed {
                message: format!("remote session {session_id} branch is closed"),
            }
        })?;
        let mut wait = Duration::from_millis(20);
        let idle = loop {
            let result = tokio::select! {
                _ = self.closing.cancelled() => {
                    return Err(MemberError::Unavailable {
                        message: "remote collaboration exposure closed".into(),
                    });
                }
                result = line_read::<u64>(
                    self.sessions.as_ref(),
                    &usage.session,
                    &line,
                    "timelineContext",
                    "idle",
                    vec![],
                ) => result,
            };
            if !matches!(result, Err(AgentError::Reloading(_))) {
                break result;
            }
            tokio::select! {
                _ = self.closing.cancelled() => {
                    return Err(MemberError::Unavailable {
                        message: "remote collaboration exposure closed".into(),
                    });
                }
                _ = tokio::time::sleep(wait) => {}
            }
            wait = (wait * 2).min(Duration::from_secs(1));
        };
        let cutoff = match idle {
            Ok(seq) => Some(seq),
            Err(error) => {
                return Err(MemberError::Failed {
                    message: error.to_string(),
                });
            }
        };
        let (last_turn_id, text, outcome) = outcome(
            self.sessions.as_ref(),
            &usage.session,
            &line,
            Some(input_id.as_str()),
            cutoff,
        )
        .await;
        Ok(MemberReply::Settled {
            last_turn_id,
            text,
            outcome,
        })
    }

    async fn handle_cancel(
        &self,
        leader_session_id: String,
        agent_id: String,
        session_id: String,
        input_id: Option<String>,
        reason: String,
    ) -> Result<MemberReply, MemberError> {
        let usage = self
            .acquire_member(&leader_session_id, &agent_id, &session_id)
            .await?;
        let line = crate::agents::session_tree::default_line(&usage.session).map_err(|_| {
            MemberError::MemberClosed {
                message: format!("remote session {session_id} branch is closed"),
            }
        })?;
        if let Some(input_id) = input_id {
            let mut after = 0;
            let mut open = None;
            for attempt in 0..2 {
                let Ok(fate) = input_fate(
                    self.sessions.as_ref(),
                    &usage.session,
                    &line,
                    &input_id,
                    &mut after,
                    &mut open,
                )
                .await
                else {
                    break;
                };
                match fate {
                    InputFate::Consumed(Some(turn)) => {
                        let _ = stop_member_turn(
                            self.sessions.as_ref(),
                            &usage.session,
                            &line,
                            &turn,
                            &reason,
                        )
                        .await;
                        return Ok(MemberReply::Ack);
                    }
                    InputFate::Consumed(None) | InputFate::Deleted => return Ok(MemberReply::Ack),
                    InputFate::Pending if attempt == 0 => {
                        use dim_agent_capabilities::agent_loop::input_queue::{
                            InputQueue, Withdrawal,
                        };
                        if let Ok(owner) = usage.session.ensure_line(&line).await
                            && let Ok(queue) = owner.service::<InputQueue>()
                            && let Ok(withdrawn) = queue
                                .withdraw(InputWithdrawData {
                                    input_id: input_id.clone(),
                                    reason: Some(reason.clone()),
                                    steer: None,
                                })
                                .await
                            && matches!(withdrawn.withdrawal, Withdrawal::Deleted { .. })
                        {
                            return Ok(MemberReply::Ack);
                        }
                        tokio::task::yield_now().await;
                    }
                    InputFate::Pending => break,
                }
            }
        }
        let _ = line_call(
            self.sessions.as_ref(),
            &usage.session,
            &line,
            "timelineContext",
            "stop",
            vec![serde_json::json!(reason)],
        )
        .await;
        Ok(MemberReply::Ack)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "member message forwarding carries sender and mode metadata"
    )]
    async fn handle_message(
        &self,
        leader_session_id: String,
        sender_agent_id: String,
        sender_name: String,
        relation: String,
        agent_id: String,
        session_id: String,
        content: String,
        mode: CollaborationMessageMode,
    ) -> Result<MemberReply, MemberError> {
        let usage = self
            .acquire_member(&leader_session_id, &agent_id, &session_id)
            .await?;
        let line = crate::agents::session_tree::default_line(&usage.session).map_err(|_| {
            MemberError::MemberClosed {
                message: format!("remote session {session_id} branch is closed"),
            }
        })?;
        let input_mode = match mode {
            CollaborationMessageMode::Append => InputMode::Append,
            CollaborationMessageMode::Steer => InputMode::Steer,
        };
        let input = format_agent_message(
            &sender_agent_id,
            &leader_session_id,
            &sender_name,
            &relation,
            &content,
            input_mode,
        );
        let written = line_input(self.sessions.as_ref(), &usage.session, &line, input)
            .await
            .map_err(|error| MemberError::Failed {
                message: error.to_string(),
            })?;
        Ok(MemberReply::Delivered {
            input_id: written.id.clone(),
        })
    }

    async fn handle_read(
        &self,
        leader_session_id: String,
        agent_id: String,
        session_id: String,
        query: super::members::MemberReadQuery,
    ) -> Result<MemberReply, MemberError> {
        let usage = self
            .acquire_member(&leader_session_id, &agent_id, &session_id)
            .await?;
        let parsed = query
            .to_narrative_query()
            .map_err(|message| MemberError::InvalidInput { message })?;
        let tree = usage
            .session
            .session_service::<TimelineTree>()
            .map_err(|error| MemberError::Failed {
                message: error.to_string(),
            })?;
        let line = crate::agents::session_tree::default_line(&usage.session).map_err(|error| {
            MemberError::Failed {
                message: error.to_string(),
            }
        })?;
        let result = narrative::read(
            &tree,
            &line,
            None,
            Person::Third,
            &parsed,
            &CancellationToken::new(),
        )
        .await
        .map_err(|error| MemberError::Failed {
            message: error.to_string(),
        })?;
        let text = match result.content {
            ToolContent::Text(text) => text,
            ToolContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| block.text())
                .collect::<Vec<_>>()
                .join("\n"),
        };
        Ok(MemberReply::Read { text })
    }

    async fn handle_close(
        &self,
        leader_session_id: String,
        agent_id: String,
        session_id: String,
    ) -> Result<MemberReply, MemberError> {
        match self
            .acquire_member(&leader_session_id, &agent_id, &session_id)
            .await
        {
            Ok(usage) => {
                if let Ok(line) = crate::agents::session_tree::default_line(&usage.session) {
                    let _ = line_call(
                        self.sessions.as_ref(),
                        &usage.session,
                        &line,
                        "timelineContext",
                        "stop",
                        vec![serde_json::json!("closed by leader")],
                    )
                    .await;
                }
                drop(usage);
            }
            Err(MemberError::MemberClosed { .. }) => {}
            Err(error) => return Err(error),
        }
        self.directory
            .remove_peer_member(&leader_session_id, &session_id);
        let _ = self.index.close_session(&session_id).await;
        Ok(MemberReply::Ack)
    }
}

#[rutis::service(name = "collaborationMember")]
impl PeerMemberService {
    pub async fn call(&self, request: MemberCall) -> Result<MemberReply, MemberError> {
        if self.closing.is_cancelled() {
            return Err(MemberError::Unavailable {
                message: "remote collaboration exposure closed".into(),
            });
        }
        match request {
            MemberCall::Catalog { .. } => self.handle_catalog().await,
            MemberCall::Members { leader_session_id } => {
                self.handle_members(&leader_session_id).await
            }
            MemberCall::Start {
                leader_session_id,
                request_id,
                agent_id,
                session_id,
                cwd,
                sender_agent_id,
                sender_name,
                prompt,
            } => {
                self.handle_start(
                    leader_session_id,
                    request_id,
                    agent_id,
                    session_id,
                    cwd,
                    sender_agent_id,
                    sender_name,
                    prompt,
                )
                .await
            }
            MemberCall::Wait {
                leader_session_id,
                agent_id,
                session_id,
                input_id,
            } => {
                self.handle_wait(leader_session_id, agent_id, session_id, input_id)
                    .await
            }
            MemberCall::Cancel {
                leader_session_id,
                agent_id,
                session_id,
                input_id,
                reason,
            } => {
                self.handle_cancel(leader_session_id, agent_id, session_id, input_id, reason)
                    .await
            }
            MemberCall::Message {
                leader_session_id,
                sender_agent_id,
                sender_name,
                relation,
                agent_id,
                session_id,
                content,
                mode,
            } => {
                self.handle_message(
                    leader_session_id,
                    sender_agent_id,
                    sender_name,
                    relation,
                    agent_id,
                    session_id,
                    content,
                    mode,
                )
                .await
            }
            MemberCall::Read {
                leader_session_id,
                agent_id,
                session_id,
                query,
            } => {
                self.handle_read(leader_session_id, agent_id, session_id, query)
                    .await
            }
            MemberCall::Close {
                leader_session_id,
                agent_id,
                session_id,
            } => {
                self.handle_close(leader_session_id, agent_id, session_id)
                    .await
            }
        }
    }
}

pub(crate) struct PeerMemberPlugin {
    target: MountTarget,
    plugin_name: String,
    index: Key<AgentIndex>,
    sessions: Key<Sessions>,
    directory: Key<CollaborationDirectory>,
}

impl PeerMemberPlugin {
    pub(crate) fn from_keys(
        target: MountTarget,
        index: Key<AgentIndex>,
        sessions: Key<Sessions>,
        directory: Key<CollaborationDirectory>,
    ) -> Self {
        let plugin_name = target.plugin_name("PeerMember");
        Self {
            target,
            plugin_name,
            index,
            sessions,
            directory,
        }
    }
}

impl DynPlugin for PeerMemberPlugin {
    fn name(&self) -> &str {
        &self.plugin_name
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.index.erase(),
            self.sessions.erase(),
            self.directory.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let target = self.target.clone();
        Box::pin(async move {
            let index = ctx.require_at(&self.index)?;
            let sessions = ctx.require_at(&self.sessions)?;
            let directory = ctx.require_at(&self.directory)?;
            let closing = CancellationToken::new();
            let service = Arc::new(PeerMemberService::new(
                index,
                sessions,
                directory,
                closing.clone(),
            ));
            provide_targeted_marked_service(ctx, &target, SERVICE_COLLABORATION_MEMBER, service)?;
            ctx.effect(move || async move {
                closing.cancel();
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}

fn strip_agent_prefix(agent_id: &str, prefix: &str) -> Result<String, MemberError> {
    agent_id
        .strip_prefix(prefix)
        .filter(|bare| !bare.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| MemberError::AgentNotFound {
            message: format!("agent {agent_id:?} does not belong to {prefix}"),
        })
}

fn rewrite_outgoing_call(call: MemberCall, prefix: &str) -> Result<MemberCall, MemberError> {
    Ok(match call {
        MemberCall::Catalog { leader_session_id } => MemberCall::Catalog { leader_session_id },
        MemberCall::Members { leader_session_id } => MemberCall::Members { leader_session_id },
        MemberCall::Start {
            leader_session_id,
            request_id,
            agent_id,
            session_id,
            cwd,
            sender_agent_id,
            sender_name,
            prompt,
        } => MemberCall::Start {
            leader_session_id,
            request_id,
            agent_id: strip_agent_prefix(&agent_id, prefix)?,
            session_id,
            cwd,
            sender_agent_id,
            sender_name,
            prompt,
        },
        MemberCall::Wait {
            leader_session_id,
            agent_id,
            session_id,
            input_id,
        } => MemberCall::Wait {
            leader_session_id,
            agent_id: strip_agent_prefix(&agent_id, prefix)?,
            session_id,
            input_id,
        },
        MemberCall::Cancel {
            leader_session_id,
            agent_id,
            session_id,
            input_id,
            reason,
        } => MemberCall::Cancel {
            leader_session_id,
            agent_id: strip_agent_prefix(&agent_id, prefix)?,
            session_id,
            input_id,
            reason,
        },
        MemberCall::Message {
            leader_session_id,
            sender_agent_id,
            sender_name,
            relation,
            agent_id,
            session_id,
            content,
            mode,
        } => MemberCall::Message {
            leader_session_id,
            sender_agent_id,
            sender_name,
            relation,
            agent_id: strip_agent_prefix(&agent_id, prefix)?,
            session_id,
            content,
            mode,
        },
        MemberCall::Read {
            leader_session_id,
            agent_id,
            session_id,
            query,
        } => MemberCall::Read {
            leader_session_id,
            agent_id: strip_agent_prefix(&agent_id, prefix)?,
            session_id,
            query,
        },
        MemberCall::Close {
            leader_session_id,
            agent_id,
            session_id,
        } => MemberCall::Close {
            leader_session_id,
            agent_id: strip_agent_prefix(&agent_id, prefix)?,
            session_id,
        },
    })
}

fn rewrite_incoming_reply(reply: MemberReply, prefix: &str) -> MemberReply {
    match reply {
        MemberReply::Catalog { agents } => MemberReply::Catalog {
            agents: agents
                .into_iter()
                .map(|mut entry| {
                    entry.agent_id = format!("{prefix}{}", entry.agent_id);
                    entry
                })
                .collect(),
        },
        MemberReply::Members { members } => MemberReply::Members {
            members: members
                .into_iter()
                .map(|mut member| {
                    member.agent_id = format!("{prefix}{}", member.agent_id);
                    member
                })
                .collect(),
        },
        MemberReply::Started {
            agent_id,
            session_id,
            input_id,
        } => MemberReply::Started {
            agent_id: format!("{prefix}{agent_id}"),
            session_id,
            input_id,
        },
        other => other,
    }
}

struct MountedRemoteMemberPlugin {
    target: MountTarget,
    plugin_name: String,
    members: Key<CollaborationMembers>,
}

impl MountedRemoteMemberPlugin {
    fn new(target: MountTarget, members: Key<CollaborationMembers>) -> Self {
        let plugin_name = target.plugin_name("RemoteCollaborationMember");
        Self {
            target,
            plugin_name,
            members,
        }
    }
}

impl DynPlugin for MountedRemoteMemberPlugin {
    fn name(&self) -> &str {
        &self.plugin_name
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.members.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let target = self.target.clone();
        Box::pin(async move {
            let members = ctx.require_at(&self.members)?;
            let namespace = format!("{EXTERNAL_AGENT_KIND}:{}", target.as_str());
            let prefix = format!("{namespace}:");
            let service_name = target.service_name(SERVICE_COLLABORATION_MEMBER);
            let root = ctx.root_ctx();
            members
                .register(ctx, namespace, move |call| {
                    let root = root.clone();
                    let service_name = service_name.clone();
                    let prefix = prefix.clone();
                    Box::pin(async move {
                        let rewritten = rewrite_outgoing_call(call, &prefix)?;
                        let reply =
                            call_service::<MemberReply>(&root, &service_name, "call", (rewritten,))
                                .await
                                .map_err(MemberError::from_bridge)?;
                        Ok(rewrite_incoming_reply(reply, &prefix))
                    })
                })
                .map_err(|error| {
                    rutis::Error::from(ErrorKind::PluginFailed(Box::new(std::io::Error::other(
                        error.to_string(),
                    ))))
                })?;
            Ok(Effect::Done)
        })
    }
}

fn remote_member_target(key: &TypeKey) -> Option<(String, MountTarget)> {
    let name = key.name()?;
    if key.instance_id().is_some() || host_key(name).erase() != *key {
        return None;
    }
    let (service, target) = parse_env_service_name(name)?;
    if service == SERVICE_COLLABORATION_MEMBER && !target.is_local() {
        Some((name.to_owned(), target))
    } else {
        None
    }
}

pub(crate) struct RemoteCollaborationMembersPlugin {
    members: Key<CollaborationMembers>,
}

impl RemoteCollaborationMembersPlugin {
    pub(crate) fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            members: names.key()?,
        })
    }
}

impl DynPlugin for RemoteCollaborationMembersPlugin {
    fn name(&self) -> &str {
        "RemoteCollaborationMembers"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.members.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let members_key = self.members.clone();
        Box::pin(async move {
            let _ = ctx.require_at(&members_key)?;
            let root = ctx.root_ctx();
            let plugin_ctx = ctx.clone();
            let (tx, mut rx) =
                tokio::sync::mpsc::unbounded_channel::<(String, MountTarget, ServiceChange)>();
            let stop = CancellationToken::new();

            let worker_root = root.clone();
            let worker_ctx = plugin_ctx.clone();
            let worker_members = members_key.clone();
            let worker_stop = stop.clone();
            let worker = tokio::spawn(async move {
                let mut mounted: BTreeMap<MountTarget, FiberView> = BTreeMap::new();
                loop {
                    let next = tokio::select! {
                        biased;
                        _ = worker_stop.cancelled() => break,
                        item = rx.recv() => item,
                    };
                    let Some((name, target, change)) = next else {
                        break;
                    };
                    match change {
                        ServiceChange::Provided => {
                            let is_remote = worker_root
                                .get_at::<dyn HostDispatch>(&host_key(&name))
                                .is_some_and(|svc| svc.origin().is_some());
                            if !is_remote || mounted.contains_key(&target) {
                                continue;
                            }
                            let view = worker_ctx.plugin(MountedRemoteMemberPlugin::new(
                                target.clone(),
                                worker_members.clone(),
                            ));
                            mounted.insert(target, view);
                        }
                        ServiceChange::Removed => {
                            if let Some(view) = mounted.remove(&target) {
                                let _ = view.dispose().await;
                            }
                        }
                        _ => {}
                    }
                }
                for (_, view) in mounted {
                    let _ = view.dispose().await;
                }
            });

            let watch_tx = tx.clone();
            let subscription =
                root.on::<ServiceChanged>(move |event: Arc<ServiceChanged>, _| {
                    if event.scope.is_none()
                        && let Some((name, target)) = remote_member_target(&event.key)
                    {
                        let _ = watch_tx.send((name, target, event.change));
                    }
                    async { Ok(None) }
                })?;

            for binding in root.diagnostics().bindings {
                if binding.scope.is_none()
                    && !binding.removing
                    && let Some((name, target)) = remote_member_target(&binding.key)
                {
                    let _ = tx.send((name, target, ServiceChange::Provided));
                }
            }

            ctx.effect(move || async move {
                stop.cancel();
                let _ = subscription.dispose().await;
                drop(tx);
                let _ = worker.await;
                Ok(())
            })?;

            Ok(Effect::Done)
        })
    }
}
