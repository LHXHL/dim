use crate::{
    RunningServer,
    agents::session_tree::{default_line, ended_head},
    agents::{AgentIndex, LaunchStart, validate_launch_id},
    connection::{Connection, ConnectionHub, RpcService},
    protocol::{
        ModelPreferenceUpdate, PROTOCOL_VERSION, SessionExport, SessionExportResult, SessionImport,
        SessionImportResult, SessionOrigin, agent_unknown, session_cwd,
    },
    storage::{LaunchKeyRecord, SessionStore},
};
use dim_agent_capabilities::methods::{ErrorData, RpcError};
use dim_agent_runtime::{
    AgentError, QueryFilter, QueryOperand, QueryOutput, QueryPage, QueryPick, QuerySelect,
    QuerySpec, StoredBranch, StoredEvent, TimelineKey, TimelineQuery, TimelineQueryScope,
    TimelineReadScope, TimelineReadSegment, TimelineStore,
};
use dim_agent_types::portable::{
    PortableArchiveError, PortableExportMetadata, build_portable_archive_from_chain,
    portable_provenance_event, validate_portable_archive, validate_title_str,
};
use dim_agent_types::{
    AgentEvent, ContextConfiguredData, EventKind, ExtensionEvent, JS_MAX_SAFE_INTEGER,
    ModelConfiguration, ModelId, PermissionPolicy, PromptChange, PromptChangedData, PromptDelivery,
    PromptReference, PromptScope, ROOT_BRANCH_ID, TimelinePosition,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    num::NonZeroU64,
    sync::Arc,
};

const EXPORT_PAGE_LIMIT: u64 = 512;

pub async fn export_session(
    server: &RunningServer,
    params: SessionExport,
) -> std::result::Result<SessionExportResult, RpcError> {
    let rpc = server_rpc(server)?;
    rpc_export(&rpc, None, params).await
}

pub async fn import_session(
    server: &RunningServer,
    params: SessionImport,
) -> std::result::Result<SessionImportResult, RpcError> {
    let rpc = server_rpc(server)?;
    rpc_import(&rpc, PROTOCOL_VERSION, None, params).await
}

fn server_rpc(server: &RunningServer) -> Result<Arc<RpcService>, RpcError> {
    let hub = server
        .root()
        .get::<ConnectionHub>()
        .ok_or_else(RpcError::reloading)?;
    hub.with_rpc(Arc::clone)
}

pub(crate) async fn rpc_export(
    rpc: &RpcService,
    connection: Option<&Connection>,
    params: SessionExport,
) -> Result<SessionExportResult, RpcError> {
    if params.session_id.is_empty() {
        return Err(RpcError::invalid("sessionId must not be empty"));
    }
    if params.branch_id.as_deref().is_some_and(str::is_empty) {
        return Err(RpcError::invalid("branchId must not be empty"));
    }
    let version = rpc
        .index
        .resolved_version_of(&params.session_id)
        .await?
        .ok_or_else(RpcError::closed)?;
    if let Some(connection) = connection {
        connection.authorize_recorded_version(rpc, &params.session_id, Some(version))?;
    }
    if let Some(reason) = rpc.index.unavailable_session(&params.session_id) {
        return Err(RpcError::from(AgentError::Storage(reason)));
    }
    if rpc.index.closed(&params.session_id) || rpc.index.closing(&params.session_id) {
        return Err(RpcError::closed());
    }

    let (branch_id, cut_seq, chain) =
        if let Some((_, session)) = rpc.index.session(&params.session_id) {
            match export_from_loaded(&rpc.index, &session, &params).await {
                Ok(exported) => exported,
                Err(LoadedExportError::FallbackToStore) => {
                    let store = rpc.index.session_store().ok_or_else(RpcError::closed)?;
                    export_from_store(store, &params).await?
                }
                Err(LoadedExportError::Rpc(error)) => return Err(error),
            }
        } else {
            let store = rpc.index.session_store().ok_or_else(RpcError::closed)?;
            export_from_store(store, &params).await?
        };

    let title = match rpc.index.session_store() {
        Some(store) => store
            .metadata(&params.session_id)
            .await
            .ok()
            .and_then(|meta| meta.title)
            .map(|title| title.text),
        None => None,
    };

    let archive = build_portable_archive_from_chain(
        &chain,
        PortableExportMetadata {
            title,
            source_session_id: Some(params.session_id),
            source_branch_id: Some(branch_id),
            cut_seq: Some(cut_seq),
            exported_at_ms: None,
        },
    );
    validate_portable_archive(&archive).map_err(map_portable_archive_error)?;
    Ok(SessionExportResult { archive })
}

enum LoadedExportError {
    FallbackToStore,
    Rpc(RpcError),
}

async fn export_from_loaded(
    index: &AgentIndex,
    session: &dim_agent_runtime::Session,
    params: &SessionExport,
) -> Result<(String, u64, Vec<(String, AgentEvent)>), LoadedExportError> {
    if session.is_closing() || session.is_unloading() {
        return Err(LoadedExportError::FallbackToStore);
    }
    let branch_id = match &params.branch_id {
        Some(branch) => branch.clone(),
        None => match default_line(session) {
            Ok(branch) => branch,
            Err(AgentError::Closed(_)) => return Err(LoadedExportError::FallbackToStore),
            Err(error) => return Err(LoadedExportError::Rpc(error.into())),
        },
    };
    if matches!(ended_head(session, &branch_id), Ok(Some(_))) {
        return Err(LoadedExportError::FallbackToStore);
    }
    if matches!(session.line(&branch_id), Err(AgentError::Reloading(_))) {
        session
            .ensure_line(&branch_id)
            .await
            .map_err(|error| LoadedExportError::Rpc(error.into()))?;
    }
    let line = match index.line(&params.session_id, &branch_id) {
        Ok(line) => line,
        Err(AgentError::Closed(_) | AgentError::BranchEnded(_) | AgentError::UnknownBranch(_)) => {
            return Err(LoadedExportError::FallbackToStore);
        }
        Err(error) => return Err(LoadedExportError::Rpc(error.into())),
    };
    let published_head = line.publication().sequence();
    if let Some(requested) = params.through_seq
        && requested > published_head
    {
        return Err(LoadedExportError::Rpc(RpcError::invalid(format!(
            "throughSeq {requested} exceeds published branch head {published_head}"
        ))));
    }
    let cut_seq = params.through_seq.unwrap_or(published_head);
    if cut_seq == 0 && branch_id == ROOT_BRANCH_ID {
        return Ok((branch_id, 0, Vec::new()));
    }
    let mut chain = Vec::new();
    let mut after = None;
    let limit = NonZeroU64::new(EXPORT_PAGE_LIMIT).expect("positive export page limit");
    loop {
        let reply = match line
            .query(TimelineQuery {
                scope: TimelineQueryScope::Chain,
                include_publishing: false,
                from: None,
                through: Some(cut_seq),
                query: QuerySpec {
                    filter: None,
                    select: QuerySelect::Events,
                    group_by: Vec::new(),
                    pick: None,
                    order_by: Vec::new(),
                },
                page: Some(QueryPage { limit, after }),
            })
            .await
        {
            Ok(reply) => reply,
            Err(
                AgentError::Closed(_) | AgentError::BranchEnded(_) | AgentError::UnknownBranch(_),
            ) => return Err(LoadedExportError::FallbackToStore),
            Err(error) => return Err(LoadedExportError::Rpc(error.into())),
        };
        let QueryOutput::Events { events } = reply.result else {
            unreachable!("event selection returns events");
        };
        chain.extend(
            events
                .into_iter()
                .map(|row| (row.position.branch_id, (*row.event).clone())),
        );
        after = reply.next;
        if after.is_none() {
            break;
        }
    }
    Ok((branch_id, cut_seq, chain))
}

async fn export_from_store(
    store: &SessionStore,
    params: &SessionExport,
) -> Result<(String, u64, Vec<(String, AgentEvent)>), RpcError> {
    if store
        .session_config(&params.session_id)
        .await
        .map_err(RpcError::from)?
        .is_none()
    {
        return Err(RpcError::closed());
    }
    let timeline = store.timeline_store();
    let branches = timeline
        .branches(&params.session_id)
        .await
        .map_err(RpcError::from)?;
    let by_id: BTreeMap<&str, &StoredBranch> = branches
        .iter()
        .map(|branch| (branch.info.id.as_str(), branch))
        .collect();

    let branch_id = match &params.branch_id {
        Some(branch) => {
            if !by_id.contains_key(branch.as_str()) {
                return Err(AgentError::UnknownBranch(branch.clone()).into());
            }
            branch.clone()
        }
        None => resolve_stored_default_branch(&*timeline, &params.session_id, &by_id).await?,
    };

    let target = by_id
        .get(branch_id.as_str())
        .copied()
        .ok_or_else(|| RpcError::from(AgentError::UnknownBranch(branch_id.clone())))?;
    let published_head = target.sequence;
    if let Some(requested) = params.through_seq
        && requested > published_head
    {
        return Err(RpcError::invalid(format!(
            "throughSeq {requested} exceeds published branch head {published_head}"
        )));
    }
    let cut_seq = params.through_seq.unwrap_or(published_head);

    let segments = build_read_segments(&by_id, &branch_id, cut_seq)?;
    if segments.is_empty() {
        return Ok((branch_id, cut_seq, Vec::new()));
    }

    let scope = TimelineReadScope {
        key: TimelineKey {
            session_id: params.session_id.clone(),
            branch_id: branch_id.clone(),
        },
        through: cut_seq,
        segments,
    };
    let query = QuerySpec {
        filter: None,
        select: QuerySelect::Events,
        group_by: Vec::new(),
        pick: None,
        order_by: Vec::new(),
    };
    let limit = NonZeroU64::new(EXPORT_PAGE_LIMIT).expect("positive export page limit");
    let mut after = None;
    let mut chain = Vec::new();
    loop {
        let page = QueryPage { limit, after };
        let reply = timeline
            .query(&scope, &query, Some(&page))
            .await
            .map_err(RpcError::from)?;
        let QueryOutput::Events { events } = reply.result else {
            unreachable!("event selection returns events");
        };
        chain.extend(
            events
                .into_iter()
                .map(|row| (row.position.branch_id, (*row.event).clone())),
        );
        after = reply.next;
        if after.is_none() {
            break;
        }
    }
    Ok((branch_id, cut_seq, chain))
}

async fn resolve_stored_default_branch(
    timeline: &dyn TimelineStore,
    session_id: &str,
    by_id: &BTreeMap<&str, &StoredBranch>,
) -> Result<String, RpcError> {
    let Some(root) = by_id.get(ROOT_BRANCH_ID).copied() else {
        return Ok(ROOT_BRANCH_ID.to_owned());
    };
    if root.sequence == 0 {
        return Ok(ROOT_BRANCH_ID.to_owned());
    }
    let scope = TimelineReadScope {
        key: TimelineKey {
            session_id: session_id.to_owned(),
            branch_id: ROOT_BRANCH_ID.to_owned(),
        },
        through: root.sequence,
        segments: vec![TimelineReadSegment {
            branch_id: ROOT_BRANCH_ID.to_owned(),
            from: 1,
            through: root.sequence,
            stored_through: root.sequence,
            tail: Vec::new(),
        }],
    };
    let query = QuerySpec {
        filter: Some(QueryFilter::In {
            value: QueryOperand::Field {
                path: "kind".into(),
            },
            values: vec!["branch/default".into(), "session/forked".into()],
        }),
        select: QuerySelect::Events,
        group_by: Vec::new(),
        pick: Some(QueryPick::Last),
        order_by: Vec::new(),
    };
    let page = QueryPage {
        limit: NonZeroU64::MIN,
        after: None,
    };
    let reply = timeline
        .query(&scope, &query, Some(&page))
        .await
        .map_err(RpcError::from)?;
    let QueryOutput::Events { events } = reply.result else {
        unreachable!("event selection returns events");
    };
    if let Some(last) = events.last()
        && let EventKind::BranchDefault(data) = &last.event.kind
        && by_id.contains_key(data.branch.as_str())
    {
        return Ok(data.branch.clone());
    }
    Ok(ROOT_BRANCH_ID.to_owned())
}

fn build_read_segments(
    by_id: &BTreeMap<&str, &StoredBranch>,
    leaf_id: &str,
    leaf_cut: u64,
) -> Result<Vec<TimelineReadSegment>, RpcError> {
    let mut reverse_chain: Vec<TimelineReadSegment> = Vec::new();
    let mut visited = HashSet::new();
    let mut current_id = leaf_id;
    let mut current_cut = leaf_cut;
    loop {
        if !visited.insert(current_id.to_owned()) {
            return Err(RpcError::from(AgentError::Storage(
                "branch directory contains a cycle".into(),
            )));
        }
        let branch = by_id
            .get(current_id)
            .copied()
            .ok_or_else(|| RpcError::from(AgentError::UnknownBranch(current_id.to_owned())))?;
        let bounded_cut = current_cut.min(branch.sequence);
        if bounded_cut > 0 {
            reverse_chain.push(TimelineReadSegment {
                branch_id: branch.info.id.clone(),
                from: 1,
                through: bounded_cut,
                stored_through: branch.sequence,
                tail: Vec::new(),
            });
        }
        match (&branch.info.parent, branch.info.branch_point) {
            (Some(parent), Some(branch_point)) => {
                current_id = parent.as_str();
                current_cut = branch_point;
            }
            (None, None) => break,
            _ => {
                return Err(RpcError::from(AgentError::Storage(
                    "invalid stored branch parent metadata".into(),
                )));
            }
        }
    }
    reverse_chain.reverse();
    Ok(reverse_chain)
}

#[derive(serde::Serialize)]
struct ImportModelSelection<'a> {
    provider: &'a Option<String>,
    model_id: &'a Option<String>,
}

#[derive(serde::Serialize)]
struct ImportLaunchFingerprint<'a> {
    entry: &'static str,
    protocol_version: u32,
    cwd: &'a str,
    archive_sha256: String,
    model: Option<ImportModelSelection<'a>>,
    system_prompt_sha256: Option<String>,
    tools: &'a Option<Vec<String>>,
    permission_policy: &'a Option<PermissionPolicy>,
    agent_id: &'a Option<String>,
    interactive: &'a Option<bool>,
    origin: &'a Option<SessionOrigin>,
    language: &'a Option<dim_agent_runtime::ReplyLanguage>,
    tool_mode: &'a Option<dim_agent_runtime::ToolMode>,
    title: &'a Option<String>,
}

fn sha256_bytes_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn import_launch_fingerprint(
    params: &SessionImport,
    canonical_cwd: &str,
    protocol_version: u32,
) -> Result<String, RpcError> {
    let archive_bytes = serde_json::to_vec(&params.archive)
        .map_err(|error| RpcError::invalid(format!("archive fingerprint: {error}")))?;
    let model = params.model.as_ref().map(|model| ImportModelSelection {
        provider: &model.provider,
        model_id: &model.model_id,
    });
    let fingerprint = ImportLaunchFingerprint {
        entry: "session.import",
        protocol_version,
        cwd: canonical_cwd,
        archive_sha256: sha256_bytes_hex(&archive_bytes),
        model,
        system_prompt_sha256: params
            .system_prompt
            .as_deref()
            .map(|text| sha256_bytes_hex(text.as_bytes())),
        tools: &params.tools,
        permission_policy: &params.permission_policy,
        agent_id: &params.agent_id,
        interactive: &params.interactive,
        origin: &params.origin,
        language: &params.language,
        tool_mode: &params.tool_mode,
        title: &params.title,
    };
    serde_json::to_string(&fingerprint)
        .map_err(|error| RpcError::invalid(format!("import key fingerprint: {error}")))
}

fn map_portable_archive_error(error: PortableArchiveError) -> RpcError {
    match &error {
        PortableArchiveError::ForbiddenAuthorityOverride { .. } => {
            RpcError::app(-32000, "permission_escalation", error.to_string())
        }
        PortableArchiveError::ArchiveTooLarge { .. } => {
            RpcError::app(-32000, "archive_too_large", error.to_string())
        }
        PortableArchiveError::UnsupportedFileReference { .. } => {
            RpcError::app(-32000, "unsupported_file_reference", error.to_string())
        }
        _ => RpcError::invalid(error.to_string()),
    }
}

fn import_launch_conflict() -> RpcError {
    RpcError::app(
        -32000,
        "session_launch_conflict",
        "importKey/launchKey was already used with different Session import content",
    )
}

fn session_closed_with_id(session_id: &str) -> RpcError {
    let mut details = BTreeMap::new();
    details.insert("sessionId".into(), Value::String(session_id.into()));
    RpcError {
        code: -32000,
        message: format!("Session {session_id} is closed"),
        data: Some(ErrorData {
            app_error: "session_closed".into(),
            details,
            daemon_busy: None,
        }),
    }
}

async fn import_result_from_key(
    rpc: &RpcService,
    record: LaunchKeyRecord,
    fingerprint: &str,
) -> Result<SessionImportResult, RpcError> {
    if record.fingerprint != fingerprint {
        return Err(import_launch_conflict());
    }
    let Some(session_id) = record.session_id.clone() else {
        return Err(RpcError::reloading());
    };
    if rpc.index.closing(&session_id) || rpc.index.closed(&session_id) {
        return Err(session_closed_with_id(&session_id));
    }
    let exists = rpc
        .index
        .session_exists(&session_id)
        .await
        .map_err(RpcError::from)?;
    if !record.published {
        if !exists {
            rpc.index
                .delete_launch_key(
                    record.launch_id.clone(),
                    session_id.clone(),
                    record.created_at_ms,
                )
                .await
                .map_err(RpcError::from)?;
            return Err(RpcError::reloading());
        }
        rpc.index
            .set_launch_published(record.launch_id.clone(), session_id.clone())
            .await
            .map_err(RpcError::from)?;
    } else if !exists {
        return Err(session_closed_with_id(&session_id));
    }
    let receipt_text = record.policy.as_deref().ok_or_else(|| {
        RpcError::from(AgentError::Storage(
            "the stored import receipt is missing".into(),
        ))
    })?;
    let receipt: SessionImportResult = serde_json::from_str(receipt_text).map_err(|error| {
        RpcError::from(AgentError::Storage(format!(
            "the stored import receipt is invalid: {error}"
        )))
    })?;
    if receipt.session_id != session_id {
        return Err(RpcError::from(AgentError::Storage(
            "the stored import receipt does not match its Session".into(),
        )));
    }
    Ok(receipt)
}

fn last_archive_configuration(events: &[AgentEvent]) -> Option<&ContextConfiguredData> {
    events.iter().rev().find_map(|event| match &event.kind {
        EventKind::ContextConfigured(data) => Some(data),
        _ => None,
    })
}

fn configuration_matches_model(
    cfg: &ModelConfiguration,
    model: &dim_agent_types::ModelSelection,
) -> bool {
    cfg.provider_id == model.provider_id
        && cfg.model_id == model.model_id
        && cfg.capability_snapshot == model.capability_snapshot
        && cfg.config == model.config
        && cfg.metadata == model.metadata
}

fn folded_prompt_recovery(events: &[AgentEvent]) -> Option<Value> {
    let mut fold = PromptRecoveryFold::default();
    for event in events {
        fold.push(event);
    }
    (fold.prompt_events >= 2).then(|| fold.snapshot())
}

#[derive(Default)]
pub(crate) struct PromptRecoveryFold {
    pub(crate) prompt_events: usize,
    entries: BTreeMap<(String, PromptScope), (String, u64, PromptDelivery)>,
    revision: Option<PromptReference>,
    system_revision: Option<PromptReference>,
    changed_through: Option<TimelinePosition>,
}

impl PromptRecoveryFold {
    pub(crate) fn push(&mut self, event: &AgentEvent) {
        if let EventKind::PromptChanged(data) = &event.kind {
            self.changed(event.id.clone(), data, event.sequence);
        }
    }

    pub(crate) fn retain_system(&mut self, data: &mut PromptChangedData) {
        data.changes.retain(|change| match change {
            PromptChange::Set { entry } => entry.delivery == PromptDelivery::System,
            PromptChange::Revoke { source, scope } => self
                .entries
                .get(&(source.clone(), scope.clone()))
                .is_some_and(|(_, _, delivery)| *delivery == PromptDelivery::System),
        });
        data.inputs.clear();
    }

    fn changed(&mut self, id: String, data: &PromptChangedData, sequence: u64) {
        self.prompt_events += 1;
        let current_ref = PromptReference {
            timeline: ROOT_BRANCH_ID.to_owned(),
            revision: data.revision.clone(),
        };
        let mut system_changed = false;
        for (index, change) in data.changes.iter().enumerate() {
            match change {
                PromptChange::Set { entry } => {
                    system_changed |= entry.delivery == PromptDelivery::System;
                    let key = (entry.source.clone(), entry.scope.clone());
                    if let Some((_, _, previous)) = self
                        .entries
                        .insert(key, (id.clone(), index as u64, entry.delivery))
                    {
                        system_changed |= previous == PromptDelivery::System;
                    }
                }
                PromptChange::Revoke { source, scope } => {
                    system_changed |= self
                        .entries
                        .remove(&(source.clone(), scope.clone()))
                        .is_some_and(|(_, _, delivery)| delivery == PromptDelivery::System);
                }
            }
        }
        self.revision = Some(current_ref.clone());
        if system_changed {
            self.system_revision = Some(current_ref);
        }
        self.changed_through = Some(TimelinePosition {
            branch_id: ROOT_BRANCH_ID.to_owned(),
            sequence,
        });
    }

    pub(crate) fn snapshot(&self) -> Value {
        let entry_refs: Vec<Value> = self
            .entries
            .iter()
            .map(|((source, scope), (event_id, element_index, _))| {
                serde_json::json!({
                    "source": source,
                    "scope": scope,
                    "event_id": event_id,
                    "element_index": element_index,
                })
            })
            .collect();
        serde_json::json!({
            "schema": "prompt-state/v2",
            "changed_through": self.changed_through,
            "state": {
                "entries": entry_refs,
                "revision": self.revision,
                "system_revision": self.system_revision,
            }
        })
    }
}

pub(crate) async fn rpc_import(
    rpc: &RpcService,
    protocol_version: u32,
    scope: Option<&str>,
    params: SessionImport,
) -> Result<SessionImportResult, RpcError> {
    let store = rpc
        .index
        .session_store()
        .ok_or_else(|| RpcError::app(-32601, "unknown_method", "Method requires native storage"))?;

    if params.import_key.is_some() && params.launch_key.is_some() {
        return Err(RpcError::invalid(
            "importKey and launchKey are mutually exclusive",
        ));
    }
    let idempotency_key = params
        .import_key
        .as_deref()
        .or(params.launch_key.as_deref())
        .map(str::to_owned);
    if let Some(key) = &idempotency_key {
        validate_launch_id(key).map_err(RpcError::invalid)?;
    }

    validate_portable_archive(&params.archive).map_err(map_portable_archive_error)?;
    let now = dim_agent_runtime::core::unix_millis().min(JS_MAX_SAFE_INTEGER);
    let provenance_event =
        portable_provenance_event(&params.archive, uuid::Uuid::now_v7().to_string(), now)
            .map_err(map_portable_archive_error)?;
    let imported_events = params.archive.events.len() as u64;

    if params
        .tools
        .as_ref()
        .is_some_and(|tools| tools.iter().any(|name| name.trim().is_empty()))
        || params.permission_policy.as_ref().is_some_and(|policy| {
            policy
                .allowed_tools
                .iter()
                .chain(&policy.disallowed_tools)
                .any(|name| name.trim().is_empty())
        })
    {
        return Err(RpcError::invalid("Tool names must not be empty"));
    }

    if let Some(title) = &params.title {
        validate_title_str(title).map_err(RpcError::invalid)?;
    }

    let cwd = session_cwd(&params.cwd).await?;
    rpc.config.check_local_cwd(std::path::Path::new(&cwd))?;
    let host = rpc.index.host(params.agent_id.as_deref()).ok_or_else(|| {
        let agent_id = params
            .agent_id
            .as_deref()
            .unwrap_or(rpc.index.default_agent_id());
        match rpc.index.unavailable_agent(agent_id) {
            Some(reason) => RpcError::from(AgentError::Storage(reason)),
            None => agent_unknown(),
        }
    })?;
    if let Some(driver) = &host.driver
        && !driver.prior_history
    {
        return Err(RpcError::app(
            -32000,
            "unsupported",
            format!(
                "External agent driver `{}` does not support importing with prior history",
                driver.driver_id
            ),
        ));
    }
    let origin = match params.origin {
        None | Some(SessionOrigin::Client) => SessionOrigin::Client,
        Some(SessionOrigin::Acp) => SessionOrigin::Acp,
        Some(_) => {
            return Err(RpcError::invalid(
                "a client may declare client or acp as a Session origin",
            ));
        }
    };

    let profile = host.profile();
    let mut config = crate::agents::session_config(&profile, &rpc.config.session_defaults);
    config.cwd = cwd.clone();
    if let Some(requested) = &params.permission_policy {
        if !requested.within(&config.permission_policy) {
            return Err(RpcError::app(
                -32000,
                "permission_escalation",
                "Imported Session permissionPolicy cannot widen host safety authority",
            ));
        }
        config.permission_policy = requested.clone();
    }
    if let Some(prompt) = &params.system_prompt {
        config.system_prompt = prompt.clone();
    }
    if let Some(tools) = &params.tools {
        config.tools = Some(tools.clone());
    }
    config.exclude_codemode_below(protocol_version);
    if let Some(interactive) = params.interactive {
        config.interactive = interactive;
    }
    if let Some(language) = params.language {
        config.language = Some(language);
    }
    if let Some(mode) = params.tool_mode {
        config.tool_mode = mode;
    }

    let effective_title = params
        .title
        .clone()
        .or_else(|| params.archive.title.clone());

    let mut claim = None;
    if let Some(key) = &idempotency_key {
        let fingerprint = import_launch_fingerprint(&params, &cwd, protocol_version)?;
        match rpc
            .index
            .begin_launch(key, &fingerprint)
            .await
            .map_err(RpcError::from)?
        {
            LaunchStart::Conflict => return Err(import_launch_conflict()),
            LaunchStart::Existing { record, flight } => {
                let result = import_result_from_key(rpc, record, &fingerprint).await;
                drop(flight);
                return result;
            }
            LaunchStart::Claimed(claimed) => claim = Some(claimed),
        }
    }

    if let Some(driver) = host.driver.as_ref() {
        config.model = dim_agent_types::ModelSelection {
            provider_id: params
                .model
                .as_ref()
                .and_then(|model| model.provider.clone())
                .unwrap_or_else(|| driver.driver_id.clone()),
            model_id: params
                .model
                .as_ref()
                .and_then(|model| model.model_id.clone())
                .unwrap_or_default(),
            capability_snapshot: None,
            config: None,
            metadata: None,
        };
    } else {
        rpc.session_model(
            &mut config,
            &profile,
            params.model.clone(),
            ModelPreferenceUpdate::default(),
            None,
            scope,
        )
        .await?;
    }

    let mut records: Vec<StoredEvent> = Vec::with_capacity(params.archive.events.len() + 3);
    for event in &params.archive.events {
        records.push(StoredEvent {
            batch_end: event.sequence,
            event: Arc::new(event.clone()),
            trace: None,
        });
    }
    records.push(StoredEvent {
        batch_end: provenance_event.sequence,
        event: Arc::new(provenance_event),
        trace: None,
    });

    if let Some(previous_cfg) = last_archive_configuration(&params.archive.events)
        && !configuration_matches_model(&previous_cfg.settings, &config.model)
    {
        let next_seq = records.last().map_or(1, |record| record.event.sequence + 1);
        let now = dim_agent_runtime::core::unix_millis().min(JS_MAX_SAFE_INTEGER);
        let adopt_event = AgentEvent {
            id: uuid::Uuid::now_v7().to_string(),
            sequence: next_seq,
            create_at: now,
            tags: Some(vec!["import:portable-archive".into()]),
            parent_call_id: None,
            kind: EventKind::ContextConfigured(ContextConfiguredData {
                timeline: ROOT_BRANCH_ID.to_owned(),
                revision: uuid::Uuid::new_v4().to_string(),
                previous: Some(PromptReference {
                    timeline: ROOT_BRANCH_ID.to_owned(),
                    revision: previous_cfg.revision.clone(),
                }),
                prompt: previous_cfg.prompt.clone(),
                settings: Box::new(ModelConfiguration {
                    provider_id: config.model.provider_id.clone(),
                    model_id: config.model.model_id.clone(),
                    capability_snapshot: config.model.capability_snapshot.clone(),
                    tools: None,
                    tool_sources: Vec::new(),
                    config: config.model.config.clone(),
                    metadata: config.model.metadata.clone(),
                }),
                system: None,
                system_source: None,
            }),
        };
        records.push(StoredEvent {
            event: Arc::new(adopt_event),
            trace: None,
            batch_end: next_seq,
        });
    }

    if let Some(recovered) = folded_prompt_recovery(&params.archive.events) {
        let next_seq = records.last().map_or(1, |record| record.event.sequence + 1);
        let now = dim_agent_runtime::core::unix_millis().min(JS_MAX_SAFE_INTEGER);
        let checkpoint = ExtensionEvent::new("prompt-state", "recovered", recovered)
            .map_err(|error| RpcError::invalid(error.to_string()))?;
        let checkpoint_event = AgentEvent {
            id: uuid::Uuid::now_v7().to_string(),
            sequence: next_seq,
            create_at: now,
            tags: Some(vec!["import:portable-archive".into()]),
            parent_call_id: None,
            kind: EventKind::Extension(checkpoint),
        };
        records.push(StoredEvent {
            event: Arc::new(checkpoint_event),
            trace: None,
            batch_end: next_seq,
        });
    }

    let sequence = records.last().map_or(0, |record| record.event.sequence);
    let session_id = uuid::Uuid::new_v4().to_string();
    let result = SessionImportResult {
        session_id: session_id.clone(),
        model: ModelId {
            provider_id: config.model.provider_id.clone(),
            model_id: config.model.model_id.clone(),
        },
        model_preferences: crate::provider::adopted_selection_preferences(
            config.model.config.as_ref(),
            config.model.metadata.as_ref(),
        ),
        imported_events,
        sequence,
    };

    let launch_input = if let Some(claimed) = claim.as_mut() {
        let receipt_json = serde_json::to_string(&result)
            .map_err(|error| RpcError::invalid(format!("import receipt: {error}")))?;
        if let Some(record) = rpc
            .index
            .reserve_launch(claimed)
            .await
            .map_err(RpcError::from)?
        {
            return import_result_from_key(rpc, record, claimed.fingerprint()).await;
        }
        Some(claimed.input(receipt_json, None))
    } else {
        None
    };

    let release_key = launch_input.clone();

    if let Err(error) = store
        .import_session(
            &session_id,
            &config,
            &host.agent_id,
            protocol_version,
            origin,
            effective_title,
            records,
            launch_input,
        )
        .await
    {
        if let Some(input) = &release_key
            && !matches!(error, AgentError::Reloading(_))
        {
            let _ = rpc
                .index
                .release_launch_key(input.launch_id.clone(), input.reserved_at_ms)
                .await;
        }
        return Err(error.into());
    }

    rpc.index
        .insert_version(&session_id, &host.agent_id, protocol_version);
    rpc.index.retain_versions();

    Ok(result)
}
