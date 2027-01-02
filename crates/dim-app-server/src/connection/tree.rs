use super::*;
use crate::agents::session_tree::ended_head;
use crate::connection::tree_protocol as wire;
use crate::mcp::identity::ToolIdentities;
use dim_agent_capabilities::agent_loop::input_queue::{
    SubmitCheckAnswer, SubmitCheckError, SubmitCheckRequest, SubmitChecks, SubmitEntry,
    history_replacements, input_replacements,
};
use dim_agent_capabilities::file_storage::images::RequestImageBudget;
use dim_agent_capabilities::host::{InputFileError, SessionFiles, cancelled_on};
use dim_agent_capabilities::prompt::Prompt;
use dim_agent_capabilities::timeline_tree::{
    TimelineTree, lock_default,
    read::{HistorySource, submission as session_submission},
};
use dim_agent_runtime::{
    AgentError, BranchOptions, Line, QueryComparison, QueryFilter, QueryOperand, QueryOrder,
    QueryOrderKey, QueryOutput, QueryPage, QueryPick, QueryRow, QuerySelect, QuerySpec, QueryValue,
    TimelineQuery, TimelineQueryDirection, TimelineQueryScope,
};
use dim_agent_types::{
    AgentEvent, BranchSource, EventKind, InputBlock, InputMode, McpToolIdentity, SubmitWarning,
    TimelinePosition,
};
use std::collections::{BTreeMap, HashMap};

enum SubmissionRead {
    Search,
    Matched,
    Lookup,
}

fn publication_unknown() -> RpcError {
    RpcError::app(
        -32000,
        "submission_unknown",
        "Input was queued but publication could not be confirmed",
    )
}

fn branch_not_default() -> RpcError {
    RpcError::app(
        -32000,
        "branch_not_default",
        "The branch is no longer the default",
    )
}

fn submission_cancelled() -> RpcError {
    RpcError::app(-32000, "submission_cancelled", "Submission was cancelled")
}

async fn submission_receipt(
    tree: &TimelineTree,
    branch_id: String,
    input_id: &str,
) -> Result<SubmissionReceipt, RpcError> {
    let mut through = None;
    let mut replaced_by = None;
    let state = loop {
        let current = replaced_by.as_deref().unwrap_or(input_id);
        let result = tree
            .read(
                branch_id.clone(),
                TimelineQuery {
                    scope: TimelineQueryScope::Branch,
                    from: None,
                    through,
                    include_publishing: false,
                    query: QuerySpec {
                        filter: Some(QueryFilter::And {
                            conditions: vec![
                                QueryFilter::In {
                                    value: QueryOperand::Field {
                                        path: "kind".into(),
                                    },
                                    values: vec![
                                        "input/applied".into(),
                                        "input/consumed".into(),
                                        "input/deleted".into(),
                                    ],
                                },
                                QueryFilter::In {
                                    value: QueryOperand::Field {
                                        path: "data.input_id".into(),
                                    },
                                    values: vec![current.into()],
                                },
                            ],
                        }),
                        select: QuerySelect::Events,
                        group_by: vec![],
                        pick: Some(QueryPick::First),
                        order_by: vec![],
                    },
                    page: Some(QueryPage {
                        limit: std::num::NonZeroU64::MIN,
                        after: None,
                    }),
                },
            )
            .await?;
        let QueryOutput::Events { events } = result.result else {
            unreachable!("input disposition selects events")
        };
        let Some(row) = events.first() else {
            break SubmissionState::Queued;
        };
        match &row.event.kind {
            EventKind::InputApplied(_) | EventKind::InputConsumed(_) => {
                break SubmissionState::Released;
            }
            EventKind::InputDeleted(_) => {
                let deleted = row.position.sequence;
                let Some(next) = input_replacements(tree, &branch_id, deleted)
                    .await?
                    .remove(&deleted)
                else {
                    break SubmissionState::Deleted;
                };
                through = Some(result.through);
                replaced_by = Some(next);
            }
            _ => unreachable!("only input releases and deletions were selected"),
        }
    };
    Ok(SubmissionReceipt {
        branch_id,
        inserted: false,
        state: Some(state),
        replaced_by,
    })
}

pub(super) struct ReadyInput {
    pub data: InputMessageData,
    pub warnings: Vec<dim_agent_types::SubmitWarning>,
    pub target: dim_agent_types::ModelId,
}

pub(super) enum PreparedInput {
    Ready(Box<ReadyInput>),
    AlreadyQueued(Arc<AgentEvent>),
}

impl Connection {
    async fn submit_check(
        &self,
        rpc: &RpcService,
        session: &Session,
        request: SubmitCheckRequest,
    ) -> Result<SubmitCheckAnswer, RpcError> {
        let checks = session
            .session_service::<SubmitChecks>()
            .map_err(RpcError::from)?;
        checks
            .check(request, cancelled_on(&rpc.unloading.child_token()))
            .await
            .map_err(|error| match error {
                SubmitCheckError::Blocked { message } => {
                    RpcError::app(-32000, "input_blocked", message)
                }
                SubmitCheckError::Interrupted { .. } | SubmitCheckError::Closed { .. } => {
                    RpcError::reloading()
                }
            })
    }

    pub(super) async fn prepare_input(
        &self,
        rpc: &RpcService,
        host: &crate::agents::AgentHost,
        session: &Session,
        branch: &str,
        adopted: Option<&dim_agent_types::ModelConfiguration>,
        mut data: InputMessageData,
    ) -> Result<PreparedInput, RpcError> {
        let selected = &session.config().model;
        let (provider_id, model_id, metadata, snapshot) = match adopted {
            Some(model) => (
                &model.provider_id,
                &model.model_id,
                model.metadata.as_ref(),
                model.capability_snapshot.as_ref(),
            ),
            None => (
                &selected.provider_id,
                &selected.model_id,
                selected.metadata.as_ref(),
                selected.capability_snapshot.as_ref(),
            ),
        };
        if let Some(provider) = host.native_provider(&rpc.ctx) {
            provider.scoped_connection_owner(&self.id, metadata, false)?;
        }
        if data
            .user
            .as_ref()
            .is_some_and(UserInput::contains_runtime_thread_block)
        {
            return Err(RpcError::invalid(
                "client input must not supply runtime <dim-thread> blocks",
            ));
        }
        data.validate()
            .map_err(|reason| RpcError::from(AgentError::InvalidInput(reason.into())))?;
        if let Some(user) = &data.user {
            let count = user
                .content
                .iter()
                .filter(|block| matches!(block, ContentBlock::Image { .. }))
                .count();
            if count > 20 {
                return Err(RpcError::invalid("At most 20 images may be submitted"));
            }
            let mut destination = if host.is_external() {
                crate::provider::image_destination(provider_id, metadata)
            } else {
                rpc.config
                    .model_catalog
                    .as_ref()
                    .and_then(|models| models.image_destination(provider_id, model_id))
                    .unwrap_or_else(|| crate::provider::image_destination(provider_id, metadata))
            };
            let vision = snapshot.is_none_or(|snapshot| snapshot.capabilities.vision);
            let limits = snapshot.and_then(|snapshot| snapshot.capabilities.input_limits);
            let interrupted = || {
                if data.submission_id.is_some() {
                    publication_unknown()
                } else {
                    RpcError::reloading()
                }
            };
            SessionFiles::validate_uploads(
                rpc.ctx.get::<SessionFiles>().as_deref(),
                session.id(),
                &user.content,
                &rpc.unloading,
            )
            .await
            .map_err(|error| match error {
                InputFileError::Cancelled(_) => interrupted(),
                error => RpcError::from(error),
            })?;
            let image_sizes = SessionFiles::image_sizes(
                rpc.ctx.get::<SessionFiles>().as_deref(),
                session.id(),
                &user.content,
                &rpc.unloading,
            )
            .await
            .map_err(|error| match error {
                InputFileError::Cancelled(_) => interrupted(),
                InputFileError::Invalid(message) => RpcError::invalid(message),
                error => RpcError::from(error),
            })?;
            let images: Vec<(&str, u64)> = if vision {
                image_sizes
                    .iter()
                    .map(|(media_type, bytes)| (media_type.as_str(), *bytes))
                    .collect()
            } else {
                Vec::new()
            };
            let check_budget = |destination| {
                RequestImageBudget::new(limits).check_submission(&images, destination)
            };
            if let Err(overflow) = check_budget(destination) {
                let admission = async {
                    if let Some(id) = &data.submission_id
                        && let Some(event) = self
                            .line_ended_aware(session, branch)?
                            .context()
                            .lookup(id.clone())
                            .await?
                    {
                        return Ok(Some(event));
                    }
                    if destination.protocol.is_none()
                        && let Some(provider) = host.native_provider(&rpc.ctx)
                    {
                        destination.protocol = provider
                            .stored_protocol(provider_id, model_id, &rpc.unloading)
                            .await
                            .map_err(provider_error)?;
                        check_budget(destination)
                            .map_err(|error| RpcError::invalid(error.to_string()))?;
                        return Ok(None);
                    }
                    Err(RpcError::invalid(overflow.to_string()))
                };
                let event = tokio::select! {
                    biased;
                    _ = self.closed.cancelled() => return Err(interrupted()),
                    _ = rpc.unloading.cancelled() => return Err(interrupted()),
                    result = admission => result?,
                };
                if let Some(event) = event {
                    return Ok(PreparedInput::AlreadyQueued(event));
                }
            }
        }
        let checked = self
            .submit_check(
                rpc,
                session,
                SubmitCheckRequest {
                    entry: SubmitEntry::Submit,
                    branch_id: branch.to_owned(),
                    user: data.user.clone(),
                    mode: data.effective_mode(),
                    references: data.references.clone(),
                },
            )
            .await?;
        data.user = checked.user;
        data.references = checked.references;
        if rpc.index.is_draining() {
            return Err(RpcError::app(
                -32000,
                "daemon_draining",
                "Server is draining for shutdown",
            ));
        }
        Ok(PreparedInput::Ready(Box::new(ReadyInput {
            data,
            warnings: checked.warnings,
            target: dim_agent_types::ModelId {
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
            },
        })))
    }

    fn submitted(
        &self,
        event: Arc<AgentEvent>,
        warnings: Vec<SubmitWarning>,
        receipt: Option<SubmissionReceipt>,
    ) -> Reply {
        Reply::Submit(SubmitResult {
            receipt,
            event: wire::ProductEvent::input_message(
                event,
                self.protocol_version(),
                self.web_search_input(),
                self.thread_ref_input(),
            ),
            warnings,
        })
    }

    async fn receipt(&self, line: &Line, id: Option<&str>) -> Result<Option<Reply>, RpcError> {
        let Some(id) = id else { return Ok(None) };
        let event = line.context().lookup(id.to_owned()).await?;
        Ok(event.map(|event| self.submitted(event, Vec::new(), None)))
    }

    async fn submission_read<T, E: Into<RpcError>>(
        &self,
        rpc: &RpcService,
        stage: SubmissionRead,
        read: impl Future<Output = Result<T, E>>,
    ) -> Result<T, RpcError> {
        #[cfg(feature = "testing")]
        let read = async {
            if matches!(stage, SubmissionRead::Search | SubmissionRead::Lookup)
                && let Some(probe) = &rpc.config.submission_probe
                && probe
                    .hold_search
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                probe.searching.notify_one();
                probe.resume.notified().await;
            }
            read.await
        };
        let disconnected = tokio::select! {
            biased;
            _ = self.closed.cancelled() => true,
            _ = rpc.unloading.cancelled() => false,
            result = read => return result.map_err(Into::into),
        };
        Err(match stage {
            SubmissionRead::Search => RpcError::interrupted(),
            SubmissionRead::Matched => publication_unknown(),
            SubmissionRead::Lookup if disconnected => RpcError::wire(-32000, "Connection closed"),
            SubmissionRead::Lookup => RpcError::reloading(),
        })
    }

    async fn existing_submission(
        &self,
        rpc: &RpcService,
        tree: &TimelineTree,
        branch: String,
        event: Arc<AgentEvent>,
    ) -> Result<Reply, RpcError> {
        let receipt = self
            .submission_read(
                rpc,
                SubmissionRead::Matched,
                submission_receipt(tree, branch, &event.id),
            )
            .await?;
        Ok(self.submitted(event, Vec::new(), Some(receipt)))
    }

    pub(super) async fn submit(&self, rpc: &RpcService, params: Submit) -> Result<Reply, RpcError> {
        if params.text.is_some() && params.user.is_some() {
            return Err(RpcError::invalid("text and user are mutually exclusive"));
        }
        let session = self.session(rpc, &params.session_id)?;
        let host = rpc
            .index
            .host_by_session(&params.session_id)
            .ok_or_else(RpcError::closed)?;
        let branch = match params.branch_id {
            Some(branch) => branch,
            None => self.unnamed_branch(&session).map_err(RpcError::from)?,
        };
        let require_default = params.require_default;
        let submission = params.submission_id.clone();
        let across = submission.as_deref().filter(|_| params.across_branches);
        let mut checked_through = BTreeMap::new();
        let (line, tree) = if let Some(id) = across {
            let tree = crate::agents::session_tree::tree(&session)?;
            let stale = tree.directory().default != branch;
            let search = session_submission(&tree, id, Some(&mut checked_through));
            if let Some(found) = self
                .submission_read(rpc, SubmissionRead::Search, search)
                .await?
            {
                #[cfg(feature = "testing")]
                if let Some(probe) = &rpc.config.submission_probe {
                    probe.matched.notify_one();
                }
                let row = self
                    .submission_read(rpc, SubmissionRead::Matched, found.published())
                    .await?;
                return self
                    .existing_submission(rpc, &tree, row.position.branch_id, row.event)
                    .await;
            }
            if self.hub.is_submission_cancelled(&params.session_id, id) {
                return Err(submission_cancelled());
            }
            if stale {
                return Err(branch_not_default());
            }
            (self.line_ended_aware(&session, &branch)?, tree)
        } else {
            let tree = crate::agents::session_tree::tree(&session)?;
            let line = match self.line(&session, &branch) {
                Ok(line) => line,
                Err(_) if ended_head(&session, &branch).unwrap_or(None).is_some() => {
                    if let Some(id) = submission.as_deref()
                        && self.hub.is_submission_cancelled(&params.session_id, id)
                    {
                        let exists_on_branch = match session_submission(&tree, id, None).await {
                            Ok(Some(found)) => {
                                found.published().await?.position.branch_id == branch
                            }
                            Ok(None) => false,
                            Err(AgentError::AmbiguousSubmission(_)) => true,
                            Err(error) => return Err(RpcError::from(error)),
                        };
                        if !exists_on_branch {
                            return Err(submission_cancelled());
                        }
                    }
                    return Err(RpcError::from(dim_agent_runtime::AgentError::BranchEnded(
                        branch.clone(),
                    )));
                }
                Err(error) => return Err(error),
            };
            if let Some(id) = submission.as_deref()
                && self.hub.is_submission_cancelled(&params.session_id, id)
            {
                if let Some(event) = line.context().lookup(id.to_owned()).await? {
                    return Ok(self.submitted(event, Vec::new(), None));
                }
                return Err(submission_cancelled());
            }
            if require_default && tree.directory().default != branch {
                return self
                    .receipt(&line, submission.as_deref())
                    .await?
                    .ok_or_else(branch_not_default);
            }
            (line, tree)
        };
        let publication = line.publication();
        let unavailable = || {
            RpcError::app(
                -32000,
                "execution_authorization_unavailable",
                "The selected execution context is no longer available",
            )
        };
        let (adopted, guard) = if let Some(authorization) = params.authorization {
            let id = params.submission_id.as_ref().ok_or_else(unavailable)?;
            if across.is_none()
                && let Some(event) = line.context().lookup(id.clone()).await?
            {
                return Ok(self.submitted(event, Vec::new(), None));
            }
            let prompt = line.service::<dim_agent_capabilities::prompt::Prompt>()?;
            let (config, through) =
                dim_agent_capabilities::prompt::adopted_configuration(&prompt).await?;
            let config = config.ok_or_else(unavailable)?;
            if config
                .metadata
                .as_ref()
                .and_then(|m| m.startup.as_ref())
                .is_some_and(|v| v.connection.is_some())
            {
                return Err(unavailable());
            }
            (Some(config), Some((through, authorization)))
        } else {
            (
                line.get::<dim_agent_capabilities::prompt::state::PromptSnapshot>()
                    .and_then(|state| state.configuration),
                None,
            )
        };
        let user = params.user.or_else(|| {
            params.text.map(|text| UserInput {
                content: vec![ContentBlock::Text { text }],
            })
        });
        let data = InputMessageData {
            submission_id: params.submission_id,
            user,
            mode: params.mode,
            web_search: params.web_search,
            references: params.references.unwrap_or_default(),
            ..InputMessageData::default()
        };
        let (data, checked, target) = match self
            .prepare_input(rpc, &host, &session, &branch, adopted.as_ref(), data)
            .await?
        {
            PreparedInput::Ready(ready) => (ready.data, ready.warnings, ready.target),
            PreparedInput::AlreadyQueued(event) if across.is_some() => {
                return self.existing_submission(rpc, &tree, branch, event).await;
            }
            PreparedInput::AlreadyQueued(event) => {
                return Ok(self.submitted(event, Vec::new(), None));
            }
        };
        let prepared = if let Some((through, authorization)) = guard {
            use dim_agent_capabilities::host::{HostError, HostErrorKind};
            let provider = host.native_provider(&rpc.ctx).ok_or_else(unavailable)?;
            let cancel = rpc.unloading.child_token();
            let _drop = cancel.clone().drop_guard();
            let connection = tokio::select! {
                biased;
                _ = self.closed.cancelled() => return Err(unavailable()),
                _ = cancel.cancelled() => return Err(unavailable()),
                result = provider.prepare_authorized(&target, &authorization, &cancel) => result,
            }
            .map_err(|error| match error {
                HostError::Failed {
                    kind: HostErrorKind::InvalidRequest,
                    ..
                } => RpcError::app(
                    -32000,
                    "execution_authorization_denied",
                    "Execution of the selected model was not authorized",
                ),
                _ => unavailable(),
            })?;
            if rpc.index.is_draining() || self.closed.is_cancelled() || cancel.is_cancelled() {
                return Err(unavailable());
            }
            Some((through, connection))
        } else {
            None
        };
        let locked = if require_default {
            let admitted = tokio::select! {
                biased;
                _ = self.closed.cancelled() => return Err(RpcError::interrupted()),
                _ = rpc.unloading.cancelled() => return Err(RpcError::interrupted()),
                admitted = lock_default(&tree, &branch) => admitted,
            };
            if let Some(id) = across {
                let search = session_submission(&tree, id, Some(&mut checked_through));
                if let Some(found) = self
                    .submission_read(rpc, SubmissionRead::Search, search)
                    .await?
                {
                    drop(admitted);
                    let row = self
                        .submission_read(rpc, SubmissionRead::Matched, found.published())
                        .await?;
                    return self
                        .existing_submission(rpc, &tree, row.position.branch_id, row.event)
                        .await;
                }
            } else if admitted.is_none() {
                if let Some(reply) = self.receipt(&line, submission.as_deref()).await? {
                    return Ok(reply);
                }
                if submission
                    .as_deref()
                    .is_some_and(|id| self.hub.is_submission_cancelled(&params.session_id, id))
                {
                    return Err(submission_cancelled());
                }
                return Err(branch_not_default());
            }
            if admitted.is_none()
                && submission
                    .as_deref()
                    .is_some_and(|id| self.hub.is_submission_cancelled(&params.session_id, id))
            {
                return Err(submission_cancelled());
            }
            Some(admitted.ok_or_else(branch_not_default)?)
        } else {
            None
        };
        let writing = async {
            let _submission_guard = match submission.as_deref() {
                Some(id) => {
                    let gate = self.hub.submission_gate(&params.session_id, id);
                    let guard = gate.lock_owned().await;
                    if self.hub.is_submission_cancelled(&params.session_id, id) {
                        if across.is_none()
                            && let Some(event) = self
                                .line_ended_aware(&session, &branch)?
                                .context()
                                .lookup(id.to_owned())
                                .await?
                        {
                            return Ok(dim_agent_runtime::InputWrite {
                                event,
                                written: false,
                            });
                        }
                        return Err(submission_cancelled());
                    }
                    Some(guard)
                }
                None => None,
            };
            let written = match prepared {
                Some((through, connection)) => dim_agent_capabilities::agent_loop::submit_prepared(
                    &line, through, data, target, connection,
                )
                .await?
                .ok_or_else(unavailable)?,
                None => {
                    self.line_ended_aware(&session, &branch)?
                        .context()
                        .input(data)
                        .await?
                }
            };
            Ok::<_, RpcError>(written)
        };
        let written = if locked.is_some() {
            tokio::select! {
                biased;
                written = writing => written?,
                _ = self.closed.cancelled() => return Err(RpcError::interrupted()),
                _ = rpc.unloading.cancelled() => return Err(RpcError::interrupted()),
            }
        } else {
            writing.await?
        };
        drop(locked);
        let event = written.event;
        let warnings = self.warnings_for(if written.written { checked } else { Vec::new() });
        if self.protocol_version() >= 3 {
            let mut published = publication.watch();
            tokio::select! {
                biased;
                _ = self.closed.cancelled() => {},
                _ = rpc.unloading.cancelled() => {},
                result = published
                    .wait_for(|&(sequence, closed)| sequence >= event.sequence || closed) =>
                {
                    let _ = result;
                }
            }
            let failure = publication.failure();
            if publication.sequence() < event.sequence {
                if let Some(error) = failure {
                    return Err(RpcError::from(error));
                }
                return Err(publication_unknown());
            }
        }
        let receipt = if across.is_some() {
            if !written.written {
                return self.existing_submission(rpc, &tree, branch, event).await;
            }
            Some(SubmissionReceipt {
                branch_id: branch,
                inserted: true,
                state: None,
                replaced_by: None,
            })
        } else {
            None
        };
        Ok(self.submitted(event, warnings, receipt))
    }

    pub(super) async fn input_lookup(
        &self,
        rpc: &RpcService,
        params: InputLookup,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        let (event, receipt) = if params.across_branches {
            let tree = crate::agents::session_tree::tree(&session)?;
            let search = session_submission(&tree, &params.submission_id, None);
            let Some(found) = self
                .submission_read(rpc, SubmissionRead::Lookup, search)
                .await?
            else {
                return Ok(Reply::InputLookup(InputLookupResult::Unknown));
            };
            #[cfg(feature = "testing")]
            if let Some(probe) = &rpc.config.submission_probe {
                probe.matched.notify_one();
            }
            let row = self
                .submission_read(rpc, SubmissionRead::Lookup, found.published())
                .await?;
            let receipt = submission_receipt(&tree, row.position.branch_id, &row.event.id);
            let receipt = self
                .submission_read(rpc, SubmissionRead::Lookup, receipt)
                .await?;
            (row.event, Some(receipt))
        } else {
            let branch = params.branch_id.as_deref().expect("validated branchId");
            let Some(event) = self
                .line_ended_aware(&session, branch)?
                .context()
                .lookup(params.submission_id)
                .await?
            else {
                return Ok(Reply::InputLookup(InputLookupResult::Unknown));
            };
            (event, None)
        };
        Ok(Reply::InputLookup(InputLookupResult::Accepted {
            receipt,
            execution_authorized: matches!(
                &event.kind,
                EventKind::InputMessage(data) if data.handover.is_some()
            ),
            event: wire::ProductEvent::input_message(
                event,
                self.protocol_version(),
                self.web_search_input(),
                self.thread_ref_input(),
            ),
        }))
    }

    pub(super) async fn static_history(
        &self,
        rpc: &RpcService,
        params: StaticHistory,
    ) -> Result<Reply, RpcError> {
        let limit = params.limit.unwrap_or(HISTORY_PAGE_LIMIT);
        let id = &params.session_id;
        rpc.authorize_stored_version(self, id).await?;
        let held = rpc.index.read_session(id).await?;
        let (path, branch_id, after, through) =
            match (params.branch_id, params.after, params.through) {
                (None, None, None) => {
                    let path = held.history_path().await?;
                    let first = &path.chain[0];
                    let (branch, through) = (first.branch_id.clone(), first.through);
                    (Some(path), branch, 0, through)
                }
                (Some(branch), Some(after), Some(through))
                    if !branch.is_empty() && after <= through =>
                {
                    (None, branch, after, through)
                }
                _ => {
                    return Err(RpcError::invalid(
                        "Expected branchId, after and through together with after <= through",
                    ));
                }
            };
        let tree;
        let stored;
        let (source, head) = if let Some(session) = &held.session {
            tree = session.session_service::<TimelineTree>()?;
            (
                HistorySource::Live(&tree),
                tree.line(branch_id.clone())?.head,
            )
        } else {
            let store = rpc.index.session_store().ok_or_else(RpcError::closed)?;
            stored = dim_agent_capabilities::timeline_tree::read::stored_history(
                rpc.ctx.clone(),
                TimelineKey {
                    session_id: id.clone(),
                    branch_id: branch_id.clone(),
                },
                store.timeline_store(),
            )
            .await?;
            (HistorySource::Stored(&stored), stored.sequence())
        };
        if through > head {
            return Err(RpcError::invalid(
                "History endpoint exceeds published position",
            ));
        }
        let projection = if params.display {
            HistoryProjection::Display
        } else {
            HistoryProjection::Native
        };
        let read = self.history_read(source, None);
        let page = forward_page(&read, &branch_id, after, limit, through, projection).await?;
        Ok(Reply::HistoryStatic {
            path,
            branch_id,
            page,
        })
    }

    fn history_read<'a>(
        &self,
        source: HistorySource<'a>,
        line: Option<&'a Line>,
    ) -> HistoryRead<'a> {
        HistoryRead {
            source,
            line,
            version: self.protocol_version(),
            mcp_identity: self.mcp_identity(),
            web_search: self.web_search_input(),
            thread_ref: self.thread_ref_input(),
            replace: self.replace_marker(),
        }
    }

    #[tracing::instrument(parent = None, target = "dim_app_server::startup_timing", level = "trace", name = "session.history", skip_all)]
    pub(super) async fn history(
        &self,
        rpc: &RpcService,
        params: History,
        display: bool,
        options: crate::protocol::DisplayOptions,
    ) -> Result<Reply, RpcError> {
        self.wait_for_replay(&params.session_id).await?;
        let crate::protocol::DisplayOptions {
            tail,
            transcript,
            entries,
        } = options;
        if let Some(entries) = entries {
            if !tail || !transcript {
                return Err(RpcError::invalid("entries requires tail and transcript"));
            }
            if !(1..=HISTORY_ENTRY_LIMIT).contains(&entries) {
                return Err(RpcError::invalid(format!(
                    "entries must be between 1 and {HISTORY_ENTRY_LIMIT}"
                )));
            }
        }
        if transcript && !tail {
            return Err(RpcError::invalid("transcript requires tail"));
        }
        if transcript && params.limit.is_some_and(|limit| limit > HISTORY_PAGE_LIMIT) {
            return Err(RpcError::invalid(format!(
                "transcript limit must be between 1 and {HISTORY_PAGE_LIMIT}"
            )));
        }
        if tail && (params.latest_turn || params.after.is_some()) {
            return Err(RpcError::invalid(
                "tail cannot be combined with latestTurn or after",
            ));
        }
        if params.latest_turn && params.after.is_some() {
            return Err(RpcError::invalid(
                "latestTurn and after are mutually exclusive",
            ));
        }
        if params.before.is_some() && params.after.is_some() {
            return Err(RpcError::invalid("before and after are mutually exclusive"));
        }
        if params.before == Some(0) {
            return Err(RpcError::invalid("before must be at least 1"));
        }
        if (params.latest_turn || tail)
            && params.limit.is_some_and(|limit| limit > HISTORY_TURN_LIMIT)
        {
            return Err(RpcError::invalid(format!(
                "latestTurn limit must be between 1 and {HISTORY_TURN_LIMIT}"
            )));
        }
        let limit = if transcript {
            params.limit.unwrap_or(HISTORY_PAGE_LIMIT)
        } else if params.latest_turn || tail {
            params.limit.unwrap_or(HISTORY_TURN_LIMIT)
        } else {
            params.limit.unwrap_or(HISTORY_PAGE_LIMIT)
        };
        let window = tail || params.latest_turn || params.before.is_some();
        if window && !rpc.index.has_session_store() {
            return Err(RpcError::invalid(
                "history windows require the native Session store",
            ));
        }
        let session = self.session(rpc, &params.session_id)?;
        let branch = params.branch_id.as_deref().expect("validated branchId");
        let line = self.line(&session, branch).ok();
        let dispatched = line.as_ref().map(|line| line.dispatch());
        let head = match &line {
            Some(line) => line.sequence(),
            None => ended_head(&session, branch)
                .map_err(RpcError::from_session_read)?
                .ok_or_else(RpcError::closed)?,
        };
        let position = dispatched
            .as_ref()
            .map_or(head, |dispatched| dispatched.sequence);
        let through = match params.through {
            Some(through) => {
                if through > position {
                    return Err(RpcError::invalid("Future dispatched history position"));
                }
                through
            }
            None => head,
        };
        let after = params.after.unwrap_or(0);
        if after > through {
            return Err(RpcError::invalid("History cursor exceeds fixed position"));
        }
        if params.before.is_some_and(|before| before > through) {
            return Err(RpcError::invalid("History cursor exceeds fixed position"));
        }
        if let Some(line) = &line
            && dispatched.as_ref().is_some_and(|dispatched| {
                dispatched.sequence < through || dispatched.failure.is_some()
            })
        {
            tokio::select! {
                biased;
                _ = self.closed.cancelled() => return Err(RpcError::wire(-32000, "Connection closed")),
                _ = rpc.unloading.cancelled() => return Err(RpcError::reloading()),
                reached = line.reached(through) => match reached {
                    Ok(()) => {}
                    Err(error) => {
                        if let Some(failure) = line.dispatch().failure {
                            return Err(
                                RpcError::from(dim_agent_runtime::AgentError::from(failure))
                                    .for_failed_read(),
                            );
                        }
                        let ended = ended_head(&session, branch)
                            .map_err(RpcError::from_session_read)?;
                        if ended.is_none() {
                            return Err(
                                RpcError::from(dim_agent_runtime::AgentError::from(error))
                                    .for_failed_read(),
                            );
                        }
                    }
                }
            }
        }
        let tree = session
            .session_service::<TimelineTree>()
            .map_err(history_error)?;
        let open = match ended_head(&session, branch).map_err(RpcError::from_session_read)? {
            Some(_) => None,
            None => match line {
                Some(line) => Some(line),
                None => Some(self.line(&session, branch)?),
            },
        };
        let read = self.history_read(HistorySource::Live(&tree), open.as_ref());
        if window {
            let turn = if params.latest_turn {
                turn_window(&tree, branch, through).await?
            } else {
                crate::storage::TurnWindow {
                    turn_start: None,
                    window_start: 1,
                }
            };
            let before = params.before.unwrap_or_else(|| through.saturating_add(1));
            let reply = if transcript {
                display_transcript(&read, branch, before, limit, through, entries).await
            } else if tail {
                display_tail(&read, branch, before, limit, through).await
            } else {
                window_at(&read, branch, before, limit, through, turn, display).await
            };
            let reply = match reply {
                Err(error)
                    if error
                        .data
                        .as_ref()
                        .is_some_and(|data| data.app_error == "branch_ended") =>
                {
                    let ended = self.history_read(HistorySource::Live(&tree), None);
                    if transcript {
                        display_transcript(&ended, branch, before, limit, through, entries).await
                    } else if tail {
                        display_tail(&ended, branch, before, limit, through).await
                    } else {
                        window_at(&ended, branch, before, limit, through, turn, display).await
                    }
                }
                other => other,
            };
            let page = reply?;
            return Ok(if display {
                Reply::HistoryDisplay(page.into())
            } else {
                Reply::History(page)
            });
        }
        let projection = if display {
            HistoryProjection::Display
        } else {
            HistoryProjection::Native
        };
        let reply = forward_page(&read, branch, after, limit, through, projection).await;
        let reply = match reply {
            Err(error)
                if error
                    .data
                    .as_ref()
                    .is_some_and(|data| data.app_error == "branch_ended") =>
            {
                forward_page(
                    &self.history_read(HistorySource::Live(&tree), None),
                    branch,
                    after,
                    limit,
                    through,
                    projection,
                )
                .await
            }
            other => other,
        };
        reply.map(|page| {
            if display {
                Reply::HistoryDisplay(page.into())
            } else {
                Reply::History(page)
            }
        })
    }

    pub(super) async fn history_detail(
        &self,
        rpc: &RpcService,
        params: HistoryDetail,
    ) -> Result<Reply, RpcError> {
        if params.event_id.is_empty() || params.sequence == 0 {
            return Err(RpcError::invalid(
                "A detail requires an event identity and positive sequence",
            ));
        }
        let session = self.session(rpc, &params.session_id)?;
        let branch = params.branch_id.as_deref().expect("validated branchId");
        let head = match self.line(&session, branch) {
            Ok(line) => line.sequence(),
            Err(error) => ended_head(&session, branch)
                .map_err(RpcError::from_session_read)?
                .ok_or(error)?,
        };
        if params.sequence > head {
            return Err(RpcError::invalid("Future detail position"));
        }
        let query = TimelineQuery {
            scope: TimelineQueryScope::Branch,
            from: Some(dim_agent_types::TimelinePosition {
                branch_id: branch.into(),
                sequence: params.sequence,
            }),
            through: Some(params.sequence),
            include_publishing: false,
            query: QuerySpec {
                filter: Some(QueryFilter::And {
                    conditions: vec![
                        completed_compaction(),
                        QueryFilter::In {
                            value: QueryOperand::Field { path: "id".into() },
                            values: vec![params.event_id.clone().into()],
                        },
                    ],
                }),
                select: QuerySelect::Fields {
                    fields: vec!["data".into()],
                },
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            page: Some(QueryPage {
                limit: std::num::NonZeroU64::MIN,
                after: None,
            }),
        };
        let reply = match self.line(&session, branch) {
            Ok(line) => match line.query(query.clone()).await {
                Ok(reply) => Ok(reply),
                Err(AgentError::BranchEnded(_) | AgentError::UnknownBranch(_)) => {
                    session
                        .session_service::<TimelineTree>()
                        .map_err(history_error)?
                        .read(branch.to_owned(), query)
                        .await
                }
                other => other,
            },
            Err(_) => {
                session
                    .session_service::<TimelineTree>()
                    .map_err(history_error)?
                    .read(branch.to_owned(), query)
                    .await
            }
        }
        .map_err(history_error)?;
        let QueryOutput::Rows { rows } = reply.result else {
            unreachable!("detail selects data")
        };
        let Some(row) = rows.into_iter().next() else {
            return Err(RpcError::app(
                -32000,
                "detail_not_found",
                "The completed compaction is not visible at this position",
            ));
        };
        let [QueryValue::Value { value }]: [_; 1] =
            row.values.try_into().expect("compaction detail data")
        else {
            unreachable!("compaction data is present")
        };
        let detail = dim_agent_types::CompactionDetail {
            event_id: params.event_id,
            sequence: params.sequence,
            data: serde_json::from_value(value)
                .map_err(|error| RpcError::wire(-32603, error.to_string()))?,
        };
        let encoded = serde_json::value::to_raw_value(&detail)
            .map_err(|error| RpcError::wire(-32603, error.to_string()))?;
        if encoded.get().len() > REPLY_FRAME_BYTES {
            return Err(RpcError::app(
                -32000,
                "detail_too_large",
                "The compaction exceeds the display budget; export the Timeline to read the complete fact",
            ));
        }
        Ok(Reply::HistoryDetail(encoded))
    }

    pub(super) async fn keys(&self, rpc: &RpcService, params: Keys) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        let branch = params.branch_id.as_deref().expect("validated branchId");
        let ended = ended_head(&session, branch)?;
        let line = match ended {
            Some(_) => None,
            None => Some(self.line(&session, branch)?),
        };
        let head = match (&line, ended) {
            (Some(line), _) => line.sequence(),
            (None, Some(head)) => head,
            (None, None) => return Err(RpcError::closed()),
        };
        let through = match params.through {
            Some(through) if through > head => {
                return Err(RpcError::invalid("Future keyed-block position"));
            }
            Some(through) => through,
            None => head,
        };
        let tree = session
            .session_service::<TimelineTree>()
            .map_err(keys_error)?;
        let read = self.history_read(HistorySource::Live(&tree), line.as_ref());
        let entries = match scan_keys(&read, branch, through).await {
            Err(error)
                if line.is_some()
                    && error
                        .data
                        .as_ref()
                        .is_some_and(|data| data.app_error == "branch_ended") =>
            {
                scan_keys(
                    &self.history_read(HistorySource::Live(&tree), None),
                    branch,
                    through,
                )
                .await?
            }
            other => other?,
        };
        let result = wire::KeysResult { through, entries };
        let bytes = serde_json::to_vec(&result)
            .map_err(|error| RpcError::wire(-32603, error.to_string()))?
            .len();
        if bytes > REPLY_FRAME_BYTES {
            return Err(keys_too_large(bytes));
        }
        Ok(Reply::Keys(result))
    }

    pub(super) async fn branches(
        &self,
        rpc: &RpcService,
        params: Branches,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        #[cfg(feature = "testing")]
        if let Some(hold) = self.hub.take_branches_hold() {
            hold.entered.notify_one();
            hold.release.notified().await;
        }
        let directory = crate::agents::session_tree::directory(&session).map_err(RpcError::from)?;
        Ok(Reply::Branches(wire::BranchesResult {
            branches: directory.lines.into_iter().map(Into::into).collect(),
            default_branch_id: directory.default,
        }))
    }

    pub(super) async fn branch_get(
        &self,
        rpc: &RpcService,
        params: BranchRequest,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        let tree = session
            .session_service::<TimelineTree>()
            .map_err(RpcError::from)?;
        let read = tree
            .display(params.branch_id)
            .await
            .map_err(RpcError::from)?;
        let mut entry = wire::BranchDirectoryView::from(read.entry);
        entry.purpose = read.purpose;
        entry.end = read.end;
        Ok(Reply::BranchGet(entry))
    }

    pub(super) async fn branch_rename(
        &self,
        rpc: &RpcService,
        params: BranchRename,
    ) -> Result<Reply, RpcError> {
        if !dim_agent_types::is_valid_branch_title(&params.title) {
            return Err(RpcError::invalid(format!(
                "Branch title must be a single non-empty line of at most {} characters",
                dim_agent_types::BRANCH_TITLE_LIMIT
            )));
        }
        let session = self.session(rpc, &params.session_id)?;
        let entry = crate::agents::session_tree::tree(&session)?
            .rename(params.branch_id, params.title)
            .await
            .map_err(RpcError::from)?;
        Ok(Reply::BranchRename(entry.info.into()))
    }

    pub(super) async fn model_get(
        &self,
        rpc: &RpcService,
        params: GetModel,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        let branch = params.branch_id;
        let tree = session
            .session_service::<TimelineTree>()
            .map_err(RpcError::from)?;
        let live = match params.through {
            Some(_) => None,
            None if tree.end_committed(branch.clone()).map_err(RpcError::from)? => None,
            None => match session
                .line(&branch)
                .and_then(|owner| owner.service::<Prompt>())
            {
                Ok(prompt) => {
                    match dim_agent_capabilities::prompt::adopted_configuration(&prompt).await {
                        Err(AgentError::BranchEnded(_))
                        | Err(AgentError::Cancelled(_))
                        | Err(AgentError::Closed(_)) => None,
                        read => Some(read),
                    }
                }
                Err(error) => match tree.end_committed(branch.clone()) {
                    Ok(true) => None,
                    _ => return Err(RpcError::from(error)),
                },
            },
        };
        let (configuration, through) = match live {
            Some(read) => read.map_err(RpcError::from)?,
            None => {
                let adopted = tree
                    .adopted_configuration(branch.clone(), params.through)
                    .await
                    .map_err(RpcError::from)?;
                (adopted.configuration, adopted.through)
            }
        };
        Ok(Reply::ModelGet(ModelGetResult {
            branch_id: branch,
            through,
            configuration: configuration.map(ModelConfigurationView::from),
        }))
    }

    pub(super) async fn end_branch(
        &self,
        rpc: &RpcService,
        params: BranchEnd,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        crate::agents::session_tree::tree(&session)?
            .end(
                params.branch_id,
                BranchSource::Host {
                    operation_id: uuid::Uuid::new_v4().to_string(),
                },
                None,
            )
            .await
            .map_err(RpcError::from)?;
        Ok(Reply::empty())
    }

    pub(super) async fn set_default_branch(
        &self,
        rpc: &RpcService,
        params: BranchSetDefault,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        let default_branch_id = crate::agents::session_tree::tree(&session)?
            .set_default(
                params.branch_id,
                BranchSource::User {
                    operation_id: uuid::Uuid::new_v4().to_string(),
                },
            )
            .await
            .map_err(RpcError::from)?;
        Ok(Reply::BranchSetDefault(wire::SetDefaultResult {
            default_branch_id,
        }))
    }

    pub(super) async fn create_branch(
        &self,
        rpc: &RpcService,
        mut params: BranchCreate,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        let host = rpc
            .index
            .host_by_session(&params.session_id)
            .ok_or_else(RpcError::closed)?;
        let tree = crate::agents::session_tree::tree(&session)?;
        let keyed = params.creation_key.is_some();
        let parent_line = if keyed {
            None
        } else {
            let line = self.line_ended_aware(&session, &params.parent_branch_id)?;
            line.context().state().map_err(RpcError::from)?;
            Some(line)
        };
        if params.prompt.trim().is_empty() {
            return Err(RpcError::invalid("Branch prompt must not be empty"));
        }
        self.reject_without_prior_history(rpc, &params.session_id, "branching")?;
        if let Some(title) = params.title.as_deref()
            && !dim_agent_types::is_valid_branch_title(title)
        {
            return Err(RpcError::invalid(format!(
                "Branch title must be a single non-empty line of at most {} characters",
                dim_agent_types::BRANCH_TITLE_LIMIT
            )));
        }
        if !dim_agent_capabilities::host_config::get(&session)
            .map_err(RpcError::from)?
            .settings
            .tools
            .as_ref()
            .is_none_or(|tools| tools.iter().any(|name| name == "branch"))
        {
            return Err(RpcError::invalid("Branch tool is not enabled"));
        }
        match crate::agents::cut_before_attachment_companion(
            &tree,
            &params.parent_branch_id,
            params.at,
        )
        .await
        {
            Ok(at) => params.at = at,
            Err(
                AgentError::InvalidInput(_) | AgentError::UnknownBranch(_) | AgentError::Closed(_),
            ) => {}
            Err(error) => return Err(RpcError::from(error)),
        }
        let line = dim_agent_capabilities::timeline_tree::CreateLine {
            creation_key: params.creation_key.clone(),
            parent: params.parent_branch_id.clone(),
            at: params.at,
            options: BranchOptions {
                prompt: params.prompt.clone(),
                source: BranchSource::User {
                    operation_id: uuid::Uuid::new_v4().to_string(),
                },
                title: params.title.clone(),
            },
            open: None,
        };
        if keyed {
            self.check_branch_provider(rpc, &host, &session, &tree, &params)
                .await?;
            if let Some(id) = tree
                .resolve_existing(
                    line.clone(),
                    dim_agent_capabilities::timeline_tree::never_cancelled(),
                )
                .await
                .map_err(RpcError::from)?
            {
                return self.branch_create_reply(&tree, id, Vec::new());
            }
        }
        let parent_line = match parent_line {
            Some(line) => line,
            None => {
                let line = self.line_ended_aware(&session, &params.parent_branch_id)?;
                line.context().state().map_err(RpcError::from)?;
                line
            }
        };
        let boundary = dim_agent_capabilities::history::validate_context_boundary_at(
            parent_line.timeline(),
            params.at,
        )
        .await
        .map_err(RpcError::from)?;
        boundary.map_err(RpcError::invalid)?;
        if !keyed {
            self.check_branch_provider(rpc, &host, &session, &tree, &params)
                .await?;
        }
        let checked = self
            .submit_check(
                rpc,
                &session,
                SubmitCheckRequest {
                    entry: SubmitEntry::Branch,
                    branch_id: params.parent_branch_id.clone(),
                    user: Some(UserInput {
                        content: vec![ContentBlock::Text {
                            text: params.prompt.clone(),
                        }],
                    }),
                    mode: InputMode::Queue,
                    references: Vec::new(),
                },
            )
            .await?;
        let warnings = self.warnings_for(checked.warnings);
        let id = tree
            .create(
                line,
                dim_agent_capabilities::timeline_tree::never_cancelled(),
            )
            .await
            .map_err(RpcError::from)?;
        self.branch_create_reply(&tree, id, warnings)
    }
    async fn check_branch_provider(
        &self,
        rpc: &RpcService,
        host: &crate::agents::AgentHost,
        session: &Session,
        tree: &TimelineTree,
        params: &BranchCreate,
    ) -> Result<(), RpcError> {
        if let Some(provider) = host.native_provider(&rpc.ctx) {
            let adopted = tree
                .adopted_configuration(params.parent_branch_id.clone(), Some(params.at))
                .await?
                .configuration;
            let metadata = match &adopted {
                Some(model) => model.metadata.as_ref(),
                None => session.config().model.metadata.as_ref(),
            };
            provider.scoped_connection_owner(&self.id, metadata, false)?;
        }
        Ok(())
    }
    fn branch_create_reply(
        &self,
        tree: &TimelineTree,
        id: String,
        warnings: Vec<dim_agent_types::SubmitWarning>,
    ) -> Result<Reply, RpcError> {
        let branch = tree
            .line(id)
            .map(|entry| entry.info)
            .map_err(RpcError::from)?;
        let mut branch: wire::BranchInfo = branch.into();
        if self.protocol_version() < 3 {
            branch.title = None;
        }
        Ok(Reply::BranchCreate(wire::CreateResult { branch, warnings }))
    }
}

const HISTORY_PAGE_LIMIT: usize = 256;
const HISTORY_ENTRY_LIMIT: u32 = 64;
const DISPLAY_ANCHOR_KINDS: [&str; 13] = [
    "input/message",
    "input/withdraw",
    "input/deleted",
    "step/model-output-end",
    "step/tool-result",
    "turn/end",
    "exec/ended",
    "collaboration/result",
    "branch/create",
    "branch/create-failed",
    "branch/end",
    "branch/ended",
    "context/compaction",
];
const HISTORY_TURN_LIMIT: usize = 4096;
const HISTORY_TURN_BYTES: usize = 4 * 1024 * 1024;
const REPLY_FRAME_BYTES: usize = crate::connection::outbound::MAX_FRAME_BYTES - 64 * 1024;
const KEYS_PAGE: u64 = 256;
const KEYS_ENTRY_LIMIT: usize = 1024;

fn history_error(error: AgentError) -> RpcError {
    match error {
        AgentError::InvalidInput(message) => RpcError::invalid(message),
        error => RpcError::from_session_read(error),
    }
}

fn keys_error(error: AgentError) -> RpcError {
    match error {
        AgentError::InvalidInput(message) => RpcError::invalid(message),
        error => error.into(),
    }
}

fn too_many_keys() -> RpcError {
    RpcError::app(
        -32000,
        "too_many_keys",
        format!(
            "The branch has more than {KEYS_ENTRY_LIMIT} live keyed blocks; the read refuses to truncate live state"
        ),
    )
}

fn keys_too_large(bytes: usize) -> RpcError {
    RpcError::app(
        -32000,
        "keys_too_large",
        format!("The reply is {bytes} bytes; a reply frame allows {REPLY_FRAME_BYTES}"),
    )
}

async fn turn_window(
    tree: &TimelineTree,
    branch: &str,
    through: u64,
) -> Result<crate::storage::TurnWindow, RpcError> {
    if through == 0 {
        return Ok(crate::storage::TurnWindow {
            turn_start: None,
            window_start: 1,
        });
    }
    let query = |filter, pick| TimelineQuery {
        scope: TimelineQueryScope::Branch,
        from: None,
        through: Some(through),
        include_publishing: false,
        query: QuerySpec {
            filter: Some(filter),
            select: QuerySelect::Fields {
                fields: vec!["position.sequence".into()],
            },
            group_by: vec![],
            pick: Some(pick),
            order_by: vec![],
        },
        page: Some(QueryPage {
            limit: std::num::NonZeroU64::MIN,
            after: None,
        }),
    };
    let turned = tree
        .read(
            branch.to_owned(),
            query(
                QueryFilter::In {
                    value: QueryOperand::Field {
                        path: "kind".into(),
                    },
                    values: vec!["turn/start".into()],
                },
                QueryPick::Last,
            ),
        )
        .await
        .map_err(history_error)?;
    let QueryOutput::Rows { rows } = turned.result else {
        unreachable!("field selection returns rows")
    };
    let Some(row) = rows.first() else {
        return Ok(crate::storage::TurnWindow {
            turn_start: None,
            window_start: 1,
        });
    };
    let [QueryValue::Value { value: start }] = row.values.as_slice() else {
        unreachable!("turn start has a sequence")
    };
    let turn_start = start.as_u64().expect("event sequence is unsigned");
    let mut first_model = query(
        QueryFilter::In {
            value: QueryOperand::Field {
                path: "kind".into(),
            },
            values: vec!["step/model-start".into()],
        },
        QueryPick::First,
    );
    first_model.from = Some(TimelinePosition {
        branch_id: branch.into(),
        sequence: turn_start + 1,
    });
    let rows = if turn_start < through {
        let step = tree
            .read(branch.to_owned(), first_model)
            .await
            .map_err(history_error)?;
        let QueryOutput::Rows { rows } = step.result else {
            unreachable!("field selection returns rows")
        };
        rows
    } else {
        Vec::new()
    };
    let mut window_start = turn_start;
    let mut consumed = false;
    if let Some(row) = rows.first() {
        let [QueryValue::Value { value: first_step }] = row.values.as_slice() else {
            unreachable!("model start has a sequence")
        };
        let mut adopted = query(
            QueryFilter::In {
                value: QueryOperand::Field {
                    path: "kind".into(),
                },
                values: vec!["input/consumed".into()],
            },
            QueryPick::First,
        );
        adopted.from = Some(TimelinePosition {
            branch_id: branch.into(),
            sequence: turn_start + 1,
        });
        adopted.through = Some(first_step.as_u64().expect("model sequence is unsigned") - 1);
        adopted.query.pick = None;
        adopted.query.select = QuerySelect::Fields {
            fields: vec!["data.input_id".into()],
        };
        adopted.page.as_mut().unwrap().limit = std::num::NonZeroU64::new(128).unwrap();
        while adopted.from.as_ref().unwrap().sequence <= adopted.through.unwrap() {
            let reply = tree
                .read(branch.to_owned(), adopted.clone())
                .await
                .map_err(history_error)?;
            let QueryOutput::Rows { rows } = reply.result else {
                unreachable!("consumed identities")
            };
            let ids = rows
                .into_iter()
                .map(|row| {
                    let [QueryValue::Value { value }] = <[_; 1]>::try_from(row.values).unwrap()
                    else {
                        unreachable!("input identity")
                    };
                    value
                })
                .collect::<Vec<_>>();
            if !ids.is_empty() {
                let inputs = tree
                    .read(
                        branch.to_owned(),
                        query(
                            QueryFilter::In {
                                value: QueryOperand::Field { path: "id".into() },
                                values: ids,
                            },
                            QueryPick::First,
                        ),
                    )
                    .await
                    .map_err(history_error)?;
                let QueryOutput::Rows { rows } = inputs.result else {
                    unreachable!("input position")
                };
                if let Some(row) = rows.first() {
                    let [QueryValue::Value { value: sequence }] = row.values.as_slice() else {
                        unreachable!("input sequence")
                    };
                    window_start =
                        window_start.min(sequence.as_u64().expect("input sequence is unsigned"));
                    consumed = true;
                }
            }
            let Some(next) = reply.next else { break };
            adopted.page.as_mut().unwrap().after = Some(next);
        }
    }
    if !consumed {
        let newest = tree
            .read(
                branch.to_owned(),
                query(
                    QueryFilter::And {
                        conditions: vec![
                            QueryFilter::In {
                                value: QueryOperand::Field {
                                    path: "kind".into(),
                                },
                                values: vec!["input/message".into()],
                            },
                            QueryFilter::Compare {
                                left: QueryOperand::Field {
                                    path: "position.sequence".into(),
                                },
                                comparison: QueryComparison::Le,
                                right: QueryOperand::Value {
                                    value: turn_start.into(),
                                },
                            },
                        ],
                    },
                    QueryPick::Last,
                ),
            )
            .await
            .map_err(history_error)?;
        let QueryOutput::Rows { rows } = newest.result else {
            unreachable!("field selection returns rows")
        };
        if let Some(row) = rows.first() {
            let [QueryValue::Value { value: sequence }] = row.values.as_slice() else {
                unreachable!("input has a sequence")
            };
            window_start = window_start.min(sequence.as_u64().expect("event sequence is unsigned"));
        }
    }
    Ok(crate::storage::TurnWindow {
        turn_start: Some(turn_start),
        window_start,
    })
}

struct HistoryRead<'a> {
    source: HistorySource<'a>,
    line: Option<&'a Line>,
    version: u32,
    mcp_identity: bool,
    web_search: bool,
    thread_ref: bool,
    replace: bool,
}

impl HistoryRead<'_> {
    async fn read(
        &self,
        branch: &str,
        query: TimelineQuery,
    ) -> Result<dim_agent_runtime::TimelineQueryReply, AgentError> {
        match self.line {
            Some(line) => line.query(query).await,
            None => self.source.read(branch, query).await,
        }
    }

    async fn batch_end(&self, branch: &str, sequence: u64) -> Result<(), AgentError> {
        match self.line {
            Some(line) => line.batch_end(sequence).await,
            None => self.source.batch_end(branch, sequence).await,
        }
    }
}

async fn scan_keys(
    read: &HistoryRead<'_>,
    branch: &str,
    through: u64,
) -> Result<Vec<wire::KeyEntry>, RpcError> {
    let mut found: HashMap<String, (u64, usize, wire::KeyEntry)> = HashMap::new();
    let mut closed: HashSet<String> = HashSet::new();
    let opened = read
        .read(
            branch,
            TimelineQuery {
                scope: TimelineQueryScope::Branch,
                from: None,
                through: Some(through),
                include_publishing: false,
                query: QuerySpec {
                    filter: Some(QueryFilter::In {
                        value: QueryOperand::Field {
                            path: "kind".into(),
                        },
                        values: vec!["branch/start".into(), "session/forked".into()],
                    }),
                    select: QuerySelect::Fields {
                        fields: vec!["position.sequence".into()],
                    },
                    group_by: vec![],
                    pick: Some(QueryPick::Last),
                    order_by: vec![],
                },
                page: Some(QueryPage {
                    limit: std::num::NonZeroU64::MIN,
                    after: None,
                }),
            },
        )
        .await
        .map_err(keys_error)?;
    let QueryOutput::Rows { rows } = opened.result else {
        unreachable!("field selection returns rows")
    };
    let from = rows.first().map(|row| {
        let [QueryValue::Value { value: sequence }] = row.values.as_slice() else {
            unreachable!("opening has a sequence")
        };
        dim_agent_types::TimelinePosition {
            branch_id: branch.into(),
            sequence: sequence.as_u64().expect("event sequence is unsigned"),
        }
    });
    let mut after = None;
    loop {
        let page = read
            .read(
                branch,
                TimelineQuery {
                    scope: TimelineQueryScope::Branch,
                    from: from.clone(),
                    through: Some(through),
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
                                    condition: Box::new(QueryFilter::Present {
                                        value: QueryOperand::Element { path: "key".into() },
                                    }),
                                },
                                QueryFilter::Not {
                                    condition: Box::new(QueryFilter::Exists {
                                        condition: Box::new(QueryFilter::And {
                                            conditions: vec![
                                                QueryFilter::In {
                                                    value: QueryOperand::Field {
                                                        path: "kind".into(),
                                                    },
                                                    values: vec!["input/deleted".into()],
                                                },
                                                QueryFilter::Compare {
                                                    left: QueryOperand::Field {
                                                        path: "data.input_id".into(),
                                                    },
                                                    comparison: QueryComparison::Eq,
                                                    right: QueryOperand::Outer {
                                                        path: "id".into(),
                                                    },
                                                },
                                            ],
                                        }),
                                    }),
                                },
                            ],
                        }),
                        select: QuerySelect::Fields {
                            fields: vec![
                                "id".into(),
                                "position.sequence".into(),
                                "data.blocks".into(),
                            ],
                        },
                        group_by: vec![],
                        pick: None,
                        order_by: vec![QueryOrder {
                            key: QueryOrderKey::Position,
                            direction: TimelineQueryDirection::Descending,
                        }],
                    },
                    page: Some(QueryPage {
                        limit: std::num::NonZeroU64::new(KEYS_PAGE).unwrap(),
                        after,
                    }),
                },
            )
            .await
            .map_err(keys_error)?;
        let QueryOutput::Rows { rows } = page.result else {
            unreachable!("field selection returns rows")
        };
        for row in rows {
            let [
                QueryValue::Value {
                    value: serde_json::Value::String(id),
                },
                QueryValue::Value { value: sequence },
                QueryValue::Value { value: blocks },
            ] = row.values.as_slice()
            else {
                unreachable!("keyed input has id, sequence and blocks")
            };
            let sequence = sequence.as_u64().expect("event sequence is unsigned");
            let blocks: Vec<InputBlock> = serde_json::from_value(blocks.clone())
                .expect("input blocks follow their event contract");
            for (index, block) in blocks.iter().enumerate().rev() {
                let InputBlock::Raw {
                    text,
                    key: Some(key),
                    retire,
                } = block
                else {
                    continue;
                };
                if found.contains_key(key) {
                    continue;
                }
                if *retire {
                    closed.insert(key.clone());
                    continue;
                }
                if closed.contains(key) {
                    continue;
                }
                found.insert(
                    key.clone(),
                    (
                        sequence,
                        index,
                        wire::KeyEntry {
                            key: key.clone(),
                            sequence,
                            input_id: id.clone(),
                            text: text.clone(),
                        },
                    ),
                );
                if found.len() > KEYS_ENTRY_LIMIT {
                    return Err(too_many_keys());
                }
            }
        }
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    let mut entries: Vec<_> = found.into_values().collect();
    entries.sort_by_key(|(sequence, index, _)| (*sequence, *index));
    Ok(entries.into_iter().map(|(_, _, entry)| entry).collect())
}

async fn window_at(
    read: &HistoryRead<'_>,
    branch: &str,
    before: u64,
    limit: usize,
    through: u64,
    turn: crate::storage::TurnWindow,
    display: bool,
) -> Result<wire::HistoryResult, RpcError> {
    let events = window_page(
        read,
        branch,
        before,
        limit,
        through,
        turn.window_start,
        display,
    )
    .await?;
    history_window(read, branch, events, through, turn).await
}

async fn display_transcript(
    read: &HistoryRead<'_>,
    branch: &str,
    before: u64,
    limit: usize,
    through: u64,
    entries: Option<u32>,
) -> Result<wire::HistoryResult, RpcError> {
    let top = before.saturating_sub(1).min(through);
    if top == 0 {
        return Ok(wire::HistoryResult {
            events: Vec::new(),
            through,
            next_after: through,
            done: true,
            next_before: None,
            turn_start: None,
        });
    }
    let kinds = |values: &[&str]| QueryFilter::In {
        value: QueryOperand::Field {
            path: "kind".into(),
        },
        values: values.iter().map(|value| (*value).into()).collect(),
    };
    let mut template = TimelineQuery {
        scope: TimelineQueryScope::Branch,
        from: None,
        through: Some(top),
        include_publishing: false,
        query: QuerySpec {
            filter: None,
            select: QuerySelect::Fields {
                fields: vec!["position.sequence".into()],
            },
            group_by: Vec::new(),
            pick: None,
            order_by: vec![QueryOrder {
                key: QueryOrderKey::Position,
                direction: TimelineQueryDirection::Descending,
            }],
        },
        page: Some(QueryPage {
            limit: std::num::NonZeroU64::new(limit as u64).unwrap(),
            after: None,
        }),
    };
    let mut more = false;
    if let Some(entries) = entries {
        let anchor_limit = u64::from(entries) + 1;
        let mut anchor_query = template.clone();
        anchor_query.query.filter = Some(kinds(&DISPLAY_ANCHOR_KINDS));
        anchor_query.page = Some(QueryPage {
            limit: std::num::NonZeroU64::new(anchor_limit).unwrap(),
            after: None,
        });
        let page = read
            .read(branch, anchor_query)
            .await
            .map_err(history_error)?;
        let QueryOutput::Rows { rows } = page.result else {
            unreachable!("entry anchor positions")
        };
        if rows.len() == anchor_limit as usize {
            let [QueryValue::Value { value }] =
                <[_; 1]>::try_from(rows.into_iter().last().expect("anchor").values)
                    .expect("one anchor position")
            else {
                unreachable!("anchor position value")
            };
            let boundary = value.as_u64().expect("anchor event position");
            template.from = Some(TimelinePosition {
                branch_id: branch.to_owned(),
                sequence: boundary + 1,
            });
            more = true;
        }
    }
    let standard = [
        (
            false,
            kinds(&[
                "input/message",
                "input/applied",
                "input/consumed",
                "input/withdraw",
                "input/deleted",
                "step/text",
                "step/thinking",
                "step/tool-use",
                "step/tool-use-start",
                "step/tool-call",
                "step/tool-start",
                "step/tool-completed",
                "step/tool-result",
                "step/model-output-end",
                "turn/start",
                "turn/end",
                "exec/started",
                "exec/ended",
                "collaboration/request",
                "collaboration/delivered",
                "collaboration/result",
                "branch/create",
                "branch/create-failed",
                "branch/ended",
                "branch/end",
                "context/compaction-start",
            ]),
        ),
        (true, kinds(&["context/compaction"])),
    ];
    let mut candidates = std::collections::BTreeMap::new();
    for (compaction, filter) in &standard {
        let mut query = template.clone();
        query.query.filter = Some(filter.clone());
        let page = read.read(branch, query).await.map_err(history_error)?;
        more |= page.next.is_some();
        let QueryOutput::Rows { rows } = page.result else {
            unreachable!("transcript positions")
        };
        for row in rows {
            let [QueryValue::Value { value }] =
                <[_; 1]>::try_from(row.values).expect("one position")
            else {
                unreachable!("position value")
            };
            candidates.insert(value.as_u64().expect("event position"), *compaction);
        }
    }
    more |= candidates.len() > limit;
    let positions: Vec<_> = candidates.into_iter().rev().take(limit).collect();
    let (Some((_newest, _)), Some((oldest, _))) = (positions.first(), positions.last()) else {
        return Ok(wire::HistoryResult {
            events: Vec::new(),
            through,
            next_after: through,
            done: !more,
            next_before: None,
            turn_start: None,
        });
    };
    let byte_limit = HISTORY_TURN_BYTES;
    let frame_limit = REPLY_FRAME_BYTES;
    let mut kept = Vec::new();
    let mut bytes = 0;
    let mut resolver = IdentityResolver::new(*oldest);
    'body: for batch in positions.chunks(8) {
        let ordinary: Vec<_> = batch
            .iter()
            .filter(|(_, compaction)| !compaction)
            .map(|(sequence, _)| serde_json::Value::from(*sequence))
            .collect();
        let mut items = Vec::new();
        if !ordinary.is_empty() {
            let mut query = template.clone();
            query.query.filter = Some(QueryFilter::In {
                value: QueryOperand::Field {
                    path: "position.sequence".into(),
                },
                values: ordinary,
            });
            query.query.select = QuerySelect::Events;
            query.query.order_by.clear();
            let page = read.read(branch, query).await.map_err(history_error)?;
            let QueryOutput::Events { events } = page.result else {
                unreachable!("selected transcript events")
            };
            let events: Vec<_> = events.into_iter().map(|row| row.event).collect();
            let identities = resolver.resolve(read, branch, &events).await?;
            items.extend(history_items(read, branch, events, &identities).await?);
        }
        let summaries: Vec<_> = batch
            .iter()
            .filter(|(_, compaction)| *compaction)
            .map(|(sequence, _)| serde_json::Value::from(*sequence))
            .collect();
        if !summaries.is_empty() {
            let low = batch.last().unwrap().0;
            let high = batch.first().unwrap().0;
            items.extend(
                compaction_items(
                    read,
                    branch,
                    low,
                    high,
                    batch.len() as u64,
                    QueryFilter::And {
                        conditions: vec![
                            kinds(&["context/compaction"]),
                            QueryFilter::In {
                                value: QueryOperand::Field {
                                    path: "position.sequence".into(),
                                },
                                values: summaries,
                            },
                        ],
                    },
                )
                .await?,
            );
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.sequence));
        for item in items {
            if item.bytes > frame_limit {
                return Err(RpcError::app(
                    -32000,
                    "history_too_large",
                    "A display event exceeds the reply frame budget",
                ));
            }
            if bytes > 0 && bytes + item.bytes > byte_limit {
                more = true;
                break 'body;
            }
            bytes += item.bytes;
            kept.push(item);
        }
    }
    let next_before = kept.last().map(|item| item.sequence);
    kept.sort_by_key(|item| item.sequence);
    Ok(wire::HistoryResult {
        events: kept.into_iter().filter_map(|item| item.event).collect(),
        through,
        next_after: through,
        done: !more,
        next_before,
        turn_start: None,
    })
}

async fn display_tail(
    read: &HistoryRead<'_>,
    branch: &str,
    before: u64,
    limit: usize,
    through: u64,
) -> Result<wire::HistoryResult, RpcError> {
    let top = before.saturating_sub(1).min(through);
    let low = top.saturating_sub(limit.saturating_sub(1) as u64).max(1);
    let mut next = top;
    let mut bytes = 0;
    let mut kept = Vec::new();
    let mut resolver = IdentityResolver::new(low);
    'page: while next >= low && next > 0 {
        let start = next.saturating_sub(7).max(low);
        let items = window_items(
            read,
            branch,
            start,
            next,
            HistoryProjection::Display,
            false,
            &mut resolver,
        )
        .await?;
        for item in items.into_iter().rev() {
            if item.bytes > REPLY_FRAME_BYTES {
                return Err(RpcError::app(
                    -32000,
                    "history_too_large",
                    "A display event exceeds the reply frame budget",
                ));
            }
            if bytes > 0 && bytes + item.bytes > HISTORY_TURN_BYTES {
                break 'page;
            }
            bytes += item.bytes;
            kept.push(item);
        }
        next = start - 1;
    }
    kept.reverse();
    let next_before = kept.first().map(|item| item.sequence);
    let next_after = kept.last().map_or(through, |item| item.sequence);
    Ok(wire::HistoryResult {
        events: kept.into_iter().filter_map(|item| item.event).collect(),
        through,
        next_after,
        done: next_before.is_none_or(|sequence| sequence <= 1),
        next_before,
        turn_start: None,
    })
}

async fn window_page(
    read: &HistoryRead<'_>,
    branch: &str,
    before: u64,
    limit: usize,
    through: u64,
    window_start: u64,
    display: bool,
) -> Result<Vec<HistoryItem>, RpcError> {
    if through > 0 {
        read.batch_end(branch, through)
            .await
            .map_err(history_error)?;
    }
    let top = before.saturating_sub(1).min(through);
    if top == 0 || top < window_start || limit == 0 {
        return Ok(Vec::new());
    }
    let Some(end) = batch_end_at_or_below(read, branch, top, window_start).await? else {
        return Ok(Vec::new());
    };
    let low = end
        .saturating_sub(limit.saturating_sub(1) as u64)
        .max(1)
        .max(window_start);
    let low = batch_start(read, branch, low, window_start).await?;
    let mut resolver = IdentityResolver::new(low);
    let projection = if display {
        HistoryProjection::Display
    } else {
        HistoryProjection::Native
    };
    window_items(read, branch, low, end, projection, true, &mut resolver).await
}

async fn batch_end_at_or_below(
    read: &HistoryRead<'_>,
    branch: &str,
    top: u64,
    floor: u64,
) -> Result<Option<u64>, RpcError> {
    let mut probe = top;
    while probe >= floor && probe > 0 {
        match read.batch_end(branch, probe).await {
            Ok(()) => return Ok(Some(probe)),
            Err(AgentError::InvalidInput(_)) => probe -= 1,
            Err(error) => return Err(history_error(error)),
        }
    }
    Ok(None)
}

async fn batch_start(
    read: &HistoryRead<'_>,
    branch: &str,
    sequence: u64,
    floor: u64,
) -> Result<u64, RpcError> {
    let mut probe = sequence.saturating_sub(1);
    while probe >= floor && probe > 0 {
        match read.batch_end(branch, probe).await {
            Ok(()) => return Ok(probe + 1),
            Err(AgentError::InvalidInput(_)) => probe -= 1,
            Err(error) => return Err(history_error(error)),
        }
    }
    Ok(floor)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryProjection {
    Native,
    Display,
}

async fn window_items(
    read: &HistoryRead<'_>,
    branch: &str,
    low: u64,
    end: u64,
    projection: HistoryProjection,
    configuration: bool,
    resolver: &mut IdentityResolver,
) -> Result<Vec<HistoryItem>, RpcError> {
    let limit = end.saturating_sub(low).saturating_add(1).max(1);
    let filter = match projection {
        HistoryProjection::Display => QueryFilter::And {
            conditions: vec![
                wire::ProductEvent::query_filter(),
                QueryFilter::Not {
                    condition: Box::new(QueryFilter::In {
                        value: QueryOperand::Field {
                            path: "kind".into(),
                        },
                        values: if configuration {
                            vec!["context/compaction".into()]
                        } else {
                            vec!["context/compaction".into(), "context/configured".into()]
                        },
                    }),
                },
            ],
        },
        HistoryProjection::Native => wire::ProductEvent::query_filter(),
    };
    let reply = read
        .read(
            branch,
            TimelineQuery {
                scope: TimelineQueryScope::Branch,
                from: Some(dim_agent_types::TimelinePosition {
                    branch_id: branch.into(),
                    sequence: low,
                }),
                through: Some(end),
                include_publishing: false,
                query: QuerySpec {
                    filter: Some(filter),
                    select: QuerySelect::Events,
                    group_by: vec![],
                    pick: None,
                    order_by: vec![],
                },
                page: Some(QueryPage {
                    limit: std::num::NonZeroU64::new(limit).unwrap(),
                    after: None,
                }),
            },
        )
        .await
        .map_err(history_error)?;
    let QueryOutput::Events { events } = reply.result else {
        unreachable!("event selection returns events")
    };
    let mut visible = {
        let events: Vec<_> = events.into_iter().map(|row| row.event).collect();
        let identities = resolver.resolve(read, branch, &events).await?;
        history_items(read, branch, events, &identities).await?
    };
    if projection == HistoryProjection::Display {
        visible.extend(
            compaction_items(
                read,
                branch,
                low,
                end,
                limit,
                QueryFilter::In {
                    value: QueryOperand::Field {
                        path: "kind".into(),
                    },
                    values: vec!["context/compaction".into()],
                },
            )
            .await?,
        );
    }
    visible.sort_unstable_by_key(|item| item.sequence);
    let mut visible = visible.into_iter().peekable();
    Ok((low..=end)
        .map(|sequence| {
            if visible.peek().is_some_and(|item| item.sequence == sequence) {
                visible.next().unwrap()
            } else {
                HistoryItem {
                    sequence,
                    bytes: 0,
                    event: None,
                }
            }
        })
        .collect())
}

fn completed_compaction() -> QueryFilter {
    QueryFilter::And {
        conditions: [("kind", "context/compaction"), ("data.status", "completed")]
            .into_iter()
            .map(|(path, value)| QueryFilter::In {
                value: QueryOperand::Field { path: path.into() },
                values: vec![value.into()],
            })
            .collect(),
    }
}

async fn compaction_items(
    read: &HistoryRead<'_>,
    branch: &str,
    low: u64,
    end: u64,
    limit: u64,
    filter: QueryFilter,
) -> Result<Vec<HistoryItem>, RpcError> {
    let mut visible = Vec::new();
    let reply = read
        .read(
            branch,
            TimelineQuery {
                scope: TimelineQueryScope::Branch,
                from: Some(dim_agent_types::TimelinePosition {
                    branch_id: branch.into(),
                    sequence: low,
                }),
                through: Some(end),
                include_publishing: false,
                query: QuerySpec {
                    filter: Some(filter),
                    select: QuerySelect::Fields {
                        fields: [
                            "id",
                            "position.sequence",
                            "create_at",
                            "data.start",
                            "data.strategy",
                            "data.diagnostics.insufficientSpace",
                            "data.diagnostics.strategy.missingSections",
                            "data.status",
                        ]
                        .map(String::from)
                        .to_vec(),
                    },
                    group_by: vec![],
                    pick: None,
                    order_by: vec![],
                },
                page: Some(QueryPage {
                    limit: std::num::NonZeroU64::new(limit).unwrap(),
                    after: None,
                }),
            },
        )
        .await
        .map_err(history_error)?;
    let QueryOutput::Rows { rows } = reply.result else {
        unreachable!("display selects summary fields")
    };
    let mut other = Vec::new();
    for row in rows {
        let [
            id,
            sequence,
            create_at,
            start,
            strategy,
            insufficient_space,
            missing_sections,
            status,
        ]: [_; 8] = row.values.try_into().expect("compaction summary fields");
        let value = |value| match value {
            QueryValue::Value { value } => value,
            _ => unreachable!("required compaction summary field"),
        };
        let optional = |value| match value {
            QueryValue::Missing => None,
            QueryValue::Value { value } => Some(value),
            _ => unreachable!("scalar compaction summary field"),
        };
        if value(status) != "completed" {
            other.push(value(id));
            continue;
        }
        let item = wire::CompactionItem {
            id: serde_json::from_value(value(id)).expect("event id"),
            sequence: serde_json::from_value(value(sequence)).expect("event sequence"),
            create_at: serde_json::from_value(value(create_at)).expect("event creation time"),
            data: dim_agent_types::CompactionSummary {
                start: optional(start)
                    .map(|value| serde_json::from_value(value).expect("compaction start")),
                strategy: serde_json::from_value(value(strategy)).expect("compaction strategy"),
                missing_sections: optional(missing_sections)
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_default(),
                insufficient_space: optional(insufficient_space)
                    .map(|value| serde_json::from_value(value).expect("insufficient space")),
            },
        };
        let encoded = serde_json::value::to_raw_value(&item)
            .map_err(|error| RpcError::wire(-32603, error.to_string()))?;
        visible.push(HistoryItem {
            sequence: item.sequence,
            bytes: encoded.get().len(),
            event: Some(encoded),
        });
    }
    if !other.is_empty() {
        let reply = read
            .read(
                branch,
                TimelineQuery {
                    scope: TimelineQueryScope::Branch,
                    from: Some(TimelinePosition {
                        branch_id: branch.into(),
                        sequence: low,
                    }),
                    through: Some(end),
                    include_publishing: false,
                    query: QuerySpec {
                        filter: Some(QueryFilter::In {
                            value: QueryOperand::Field { path: "id".into() },
                            values: other,
                        }),
                        select: QuerySelect::Events,
                        group_by: vec![],
                        pick: None,
                        order_by: vec![],
                    },
                    page: Some(QueryPage {
                        limit: std::num::NonZeroU64::new(limit).unwrap(),
                        after: None,
                    }),
                },
            )
            .await
            .map_err(history_error)?;
        let QueryOutput::Events { events } = reply.result else {
            unreachable!("compaction events")
        };
        visible.extend(
            history_items(
                read,
                branch,
                events.into_iter().map(|event| event.event).collect(),
                &HashMap::new(),
            )
            .await?,
        );
    }
    visible.sort_unstable_by_key(|item| item.sequence);

    Ok(visible)
}

struct HistoryItem {
    sequence: u64,
    bytes: usize,
    event: Option<Box<serde_json::value::RawValue>>,
}

async fn history_items(
    read: &HistoryRead<'_>,
    branch: &str,
    events: Vec<Arc<AgentEvent>>,
    identities: &HashMap<u64, Arc<ToolIdentities>>,
) -> Result<Vec<HistoryItem>, RpcError> {
    let mut items = Vec::with_capacity(events.len());
    let mut links = HashMap::new();
    for event in events {
        let sequence = event.sequence;
        let replacement = if read.version >= 3 && matches!(event.kind, EventKind::InputDeleted(_)) {
            if !links.contains_key(&sequence) {
                links = history_replacements(read.source, branch, sequence)
                    .await
                    .map_err(history_error)?;
            }
            links.remove(&sequence)
        } else {
            None
        };
        let encoded = match wire::ProductEvent::with_identities(
            event,
            read.version,
            identities.get(&sequence).cloned(),
            read.mcp_identity,
            read.web_search,
        )
        .map(|product| product.with_thread_ref(read.thread_ref))
        .map(|product| product.with_replace_offered(read.replace))
        .map(|product| product.with_replacement(replacement))
        {
            Some(product) => Some(
                serde_json::value::to_raw_value(&product)
                    .map_err(|error| RpcError::wire(-32603, error.to_string()))?,
            ),
            None => None,
        };
        let bytes = encoded.as_ref().map_or(0, |raw| raw.get().len());
        items.push(HistoryItem {
            sequence,
            bytes,
            event: encoded,
        });
    }
    Ok(items)
}

enum InitialConfig {
    Unloaded,
    Loaded(Option<ResolvedConfiguration>),
}

struct IdentityResolver {
    low: u64,
    start: InitialConfig,
    resolved: BTreeMap<u64, Option<ResolvedConfiguration>>,
}

#[derive(Clone)]
struct ResolvedConfiguration {
    branch: String,
    sequence: u64,
    identities: Arc<ToolIdentities>,
}

impl IdentityResolver {
    fn new(low: u64) -> Self {
        Self {
            low,
            start: InitialConfig::Unloaded,
            resolved: BTreeMap::new(),
        }
    }

    async fn resolve(
        &mut self,
        read: &HistoryRead<'_>,
        branch: &str,
        events: &[Arc<AgentEvent>],
    ) -> Result<HashMap<u64, Arc<ToolIdentities>>, RpcError> {
        let mut tool_sequences: Vec<u64> = events
            .iter()
            .filter(|event| names_identity(&event.kind))
            .map(|event| event.sequence)
            .collect();
        tool_sequences.sort_unstable();
        tool_sequences.dedup();
        if read.version < 3 || !read.mcp_identity || tool_sequences.is_empty() {
            return Ok(HashMap::new());
        }
        if matches!(self.start, InitialConfig::Unloaded) {
            let loaded = self
                .configuration(
                    read,
                    branch,
                    configured_query(TimelineQueryScope::Chain, branch, None, Some(self.low)),
                )
                .await?;
            self.start = InitialConfig::Loaded(loaded);
        }
        for sequence in &tool_sequences {
            if !self.resolved.contains_key(sequence) {
                let adopted = self.predecessor(read, branch, *sequence).await?;
                self.resolved.insert(*sequence, adopted);
            }
        }
        let mut identities = HashMap::new();
        for sequence in tool_sequences {
            if let Some(Some(adopted)) = self.resolved.get(&sequence) {
                identities.insert(sequence, adopted.identities.clone());
            }
        }
        Ok(identities)
    }

    async fn configuration(
        &self,
        read: &HistoryRead<'_>,
        branch: &str,
        query: TimelineQuery,
    ) -> Result<Option<ResolvedConfiguration>, RpcError> {
        let reply = read.read(branch, query).await.map_err(history_error)?;
        let QueryOutput::Rows { rows } = reply.result else {
            unreachable!("configured rows")
        };
        Ok(rows.into_iter().next().map(configured_configuration))
    }

    async fn predecessor(
        &self,
        read: &HistoryRead<'_>,
        branch: &str,
        sequence: u64,
    ) -> Result<Option<ResolvedConfiguration>, RpcError> {
        if let Some((&below_sequence, below)) = self.resolved.range(..sequence).next_back() {
            let Some(below) = below else {
                return self
                    .branch_between(read, branch, below_sequence, sequence)
                    .await;
            };
            if below.branch == branch {
                if let Some(found) = self
                    .branch_between(read, branch, below.sequence, sequence)
                    .await?
                {
                    return Ok(Some(found));
                }
                return Ok(Some(below.clone()));
            }
            return Ok(self
                .branch_through(read, branch, sequence)
                .await?
                .or_else(|| Some(below.clone())));
        }
        if let Some((_, above)) = self.resolved.range(sequence..).next() {
            let Some(above) = above else {
                return Ok(None);
            };
            if above.branch != branch || above.sequence <= sequence {
                return Ok(Some(above.clone()));
            }
            return self.first_at_or_before(read, branch, sequence).await;
        }
        self.first_at_or_before(read, branch, sequence).await
    }

    async fn first_at_or_before(
        &self,
        read: &HistoryRead<'_>,
        branch: &str,
        sequence: u64,
    ) -> Result<Option<ResolvedConfiguration>, RpcError> {
        let start = match &self.start {
            InitialConfig::Loaded(start) => start.as_ref(),
            InitialConfig::Unloaded => None,
        };
        match start {
            Some(start) if start.branch == branch => Ok(self
                .branch_between(read, branch, start.sequence, sequence)
                .await?
                .or_else(|| Some(start.clone()))),
            _ => Ok(self
                .branch_through(read, branch, sequence)
                .await?
                .or_else(|| start.cloned())),
        }
    }

    async fn branch_through(
        &self,
        read: &HistoryRead<'_>,
        branch: &str,
        sequence: u64,
    ) -> Result<Option<ResolvedConfiguration>, RpcError> {
        self.configuration(
            read,
            branch,
            configured_query(TimelineQueryScope::Branch, branch, None, Some(sequence)),
        )
        .await
    }

    async fn branch_between(
        &self,
        read: &HistoryRead<'_>,
        branch: &str,
        below: u64,
        sequence: u64,
    ) -> Result<Option<ResolvedConfiguration>, RpcError> {
        if below >= sequence {
            return Ok(None);
        }
        self.configuration(
            read,
            branch,
            configured_query(
                TimelineQueryScope::Branch,
                branch,
                Some(below + 1),
                Some(sequence),
            ),
        )
        .await
    }
}

fn configured_query(
    scope: TimelineQueryScope,
    branch: &str,
    from: Option<u64>,
    through: Option<u64>,
) -> TimelineQuery {
    TimelineQuery {
        scope,
        from: from.map(|sequence| dim_agent_types::TimelinePosition {
            branch_id: branch.to_owned(),
            sequence,
        }),
        through,
        include_publishing: false,
        query: QuerySpec {
            filter: Some(QueryFilter::In {
                value: QueryOperand::Field {
                    path: "kind".into(),
                },
                values: vec!["context/configured".into()],
            }),
            select: QuerySelect::Fields {
                fields: [
                    "position.branch_id",
                    "position.sequence",
                    "data.settings.tools[].name",
                    "data.settings.tools[].metadata.mcpServerId",
                    "data.settings.tools[].metadata.mcpOriginalToolName",
                ]
                .map(String::from)
                .to_vec(),
            },
            group_by: vec![],
            pick: None,
            order_by: vec![QueryOrder {
                key: QueryOrderKey::Position,
                direction: TimelineQueryDirection::Descending,
            }],
        },
        page: Some(QueryPage {
            limit: std::num::NonZeroU64::MIN,
            after: None,
        }),
    }
}

fn configured_configuration(row: QueryRow) -> ResolvedConfiguration {
    let [branch, sequence, names, servers, originals]: [_; 5] =
        row.values.try_into().expect("configured identity fields");
    let QueryValue::Value {
        value: serde_json::Value::String(branch),
    } = branch
    else {
        unreachable!("configured branch")
    };
    let QueryValue::Value { value } = sequence else {
        unreachable!("configured event sequence")
    };
    let names = match names {
        QueryValue::Missing => Vec::new(),
        QueryValue::Elements { values } => values,
        _ => unreachable!("optional adopted tool array"),
    };
    let elements = |value: QueryValue| match value {
        QueryValue::Missing => Vec::new(),
        QueryValue::Elements { values } => values,
        _ => unreachable!("optional tool metadata array"),
    };
    let servers = elements(servers);
    let originals = elements(originals);
    let text = |value: &QueryValue| match value {
        QueryValue::Value {
            value: serde_json::Value::String(value),
        } => Some(value.clone()),
        QueryValue::Missing => None,
        _ => unreachable!("optional tool identity string"),
    };
    let mut identities = ToolIdentities::new();
    for (index, name) in names.iter().enumerate() {
        let QueryValue::Value {
            value: serde_json::Value::String(name),
        } = name
        else {
            unreachable!("tool name")
        };
        let server = servers.get(index).and_then(&text);
        let original = originals.get(index).and_then(&text);
        if let Some(identity) = server
            .zip(original)
            .and_then(|(server, tool)| McpToolIdentity::new(server, tool))
        {
            identities.insert(name.clone(), identity);
        }
    }
    ResolvedConfiguration {
        branch,
        sequence: value.as_u64().expect("event sequence is unsigned"),
        identities: Arc::new(identities),
    }
}

fn names_identity(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::ToolUseStart(_) | EventKind::ToolUse(_) | EventKind::ToolCall(_)
    )
}

async fn bounded_batches(
    read: &HistoryRead<'_>,
    branch: &str,
    items: &[HistoryItem],
    newest_first: bool,
    byte_limit: usize,
    frame_limit: usize,
) -> Result<std::ops::Range<usize>, RpcError> {
    if items.iter().map(|item| item.bytes).sum::<usize>() <= byte_limit {
        return Ok(0..items.len());
    }
    let (first, first_bytes) = if newest_first {
        let begin = batch_begin(read, branch, items, items.len()).await?;
        (
            begin,
            items[begin..].iter().map(|item| item.bytes).sum::<usize>(),
        )
    } else {
        let end = batch_end_from(read, branch, items, 0).await?;
        (
            end,
            items[..end].iter().map(|item| item.bytes).sum::<usize>(),
        )
    };
    if first_bytes > frame_limit {
        return Err(RpcError::app(
            -32000,
            "history_too_large",
            format!("A history batch is {first_bytes} bytes; a reply frame allows {frame_limit}"),
        ));
    }
    if newest_first {
        let mut start = items.len();
        let mut bytes = 0;
        for index in (0..items.len()).rev() {
            if bytes + items[index].bytes > byte_limit {
                break;
            }
            bytes += items[index].bytes;
            start = index;
        }
        let mut kept = start;
        while kept < items.len() {
            match read.batch_end(branch, items[kept - 1].sequence).await {
                Ok(()) => return Ok(kept..items.len()),
                Err(AgentError::InvalidInput(_)) => kept += 1,
                Err(error) => return Err(history_error(error)),
            }
        }
        return Ok(first..items.len());
    }
    let mut end = 0;
    let mut bytes = 0;
    for item in items {
        if bytes + item.bytes > byte_limit {
            break;
        }
        bytes += item.bytes;
        end += 1;
    }
    if end <= first {
        return Ok(0..first);
    }
    let mut kept = end - 1;
    loop {
        match read.batch_end(branch, items[kept].sequence).await {
            Ok(()) => return Ok(0..kept + 1),
            Err(AgentError::InvalidInput(_)) => kept -= 1,
            Err(error) => return Err(history_error(error)),
        }
    }
}

async fn batch_end_from(
    read: &HistoryRead<'_>,
    branch: &str,
    items: &[HistoryItem],
    start: usize,
) -> Result<usize, RpcError> {
    let mut end = start;
    loop {
        match read.batch_end(branch, items[end].sequence).await {
            Ok(()) => return Ok(end + 1),
            Err(AgentError::InvalidInput(_)) => end += 1,
            Err(error) => return Err(history_error(error)),
        }
    }
}

async fn forward_page(
    read: &HistoryRead<'_>,
    branch: &str,
    after: u64,
    limit: usize,
    through: u64,
    projection: HistoryProjection,
) -> Result<wire::HistoryResult, RpcError> {
    if after > 0 {
        read.batch_end(branch, after).await.map_err(history_error)?;
    }
    read.batch_end(branch, through)
        .await
        .map_err(history_error)?;
    let mut end = after.saturating_add(limit as u64).min(through);
    while end < through && end > after {
        match read.batch_end(branch, end).await {
            Ok(()) => break,
            Err(AgentError::InvalidInput(_)) => end += 1,
            Err(error) => return Err(history_error(error)),
        }
    }
    let items = if end > after {
        let mut resolver = IdentityResolver::new(after + 1);
        window_items(
            read,
            branch,
            after + 1,
            end,
            projection,
            true,
            &mut resolver,
        )
        .await?
    } else {
        Vec::new()
    };
    let (byte_limit, frame_limit) = (HISTORY_TURN_BYTES, REPLY_FRAME_BYTES);
    let keep = bounded_batches(read, branch, &items, false, byte_limit, frame_limit).await?;
    let next_after = keep
        .end
        .checked_sub(1)
        .map_or(after, |last| items[last].sequence);
    Ok(wire::HistoryResult {
        events: items
            .into_iter()
            .take(keep.end)
            .filter_map(|item| item.event)
            .collect(),
        through,
        next_after,
        done: next_after == through,
        next_before: None,
        turn_start: None,
    })
}

async fn history_window(
    read: &HistoryRead<'_>,
    branch: &str,
    mut items: Vec<HistoryItem>,
    through: u64,
    turn: crate::storage::TurnWindow,
) -> Result<wire::HistoryResult, RpcError> {
    let keep = bounded_batches(
        read,
        branch,
        &items,
        true,
        HISTORY_TURN_BYTES,
        REPLY_FRAME_BYTES,
    )
    .await?;
    let kept = items.split_off(keep.start);
    let next_before = kept.first().map(|item| item.sequence);
    let next_after = kept.last().map_or(through, |item| item.sequence);
    let done = next_before.is_none_or(|sequence| sequence <= turn.window_start);
    Ok(wire::HistoryResult {
        events: kept.into_iter().filter_map(|item| item.event).collect(),
        through,
        next_after,
        done,
        next_before,
        turn_start: turn.turn_start,
    })
}

async fn batch_begin(
    read: &HistoryRead<'_>,
    branch: &str,
    items: &[HistoryItem],
    end: usize,
) -> Result<usize, RpcError> {
    let mut begin = end - 1;
    while begin > 0 {
        match read.batch_end(branch, items[begin - 1].sequence).await {
            Ok(()) => break,
            Err(AgentError::InvalidInput(_)) => begin -= 1,
            Err(error) => return Err(history_error(error)),
        }
    }
    Ok(begin)
}
