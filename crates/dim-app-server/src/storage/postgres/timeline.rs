use super::{PostgresStorage, catalog, db_error, request, session, writer};
use crate::protocol::SessionOrigin;
use dim_agent_runtime::{
    AgentError, BoxFuture, BranchRecord, PublishCallback, QueryPage, QueryResult, QuerySpec,
    Result, SessionConfig, StoredBranch, StoredEvent, TimelineKey, TimelineReadScope,
    TimelineStore, TimelineTrace,
};
use dim_agent_types::{
    AgentEvent, ApprovalSource, BranchCreateAt, BranchSource, EventKind, ROOT_BRANCH_ID,
    RecoverySnapshot, SessionForkedData,
};
use serde::{Serialize, de::DeserializeOwned};
use std::sync::Arc;
use tokio_postgres::{GenericClient, Row, Transaction};

pub struct PostgresTimelineStore {
    pub(in crate::storage) db: Arc<PostgresStorage>,
    pub(in crate::storage) sweep_files: Arc<tokio::sync::Notify>,
    writer: writer::Writer,
}
impl PostgresTimelineStore {
    pub fn new(db: Arc<PostgresStorage>) -> Arc<Self> {
        Arc::new(Self {
            writer: writer::Writer::start(db.clone()),
            db,
            sweep_files: Default::default(),
        })
    }
    pub async fn shutdown(&self) -> Result<()> {
        self.writer.shutdown().await
    }
}

pub(super) fn integer(value: u64) -> Result<i64> {
    i64::try_from(value)
        .map_err(|_| AgentError::Storage("Timeline sequence exceeds PostgreSQL range".into()))
}
pub(super) fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|e| AgentError::Storage(e.to_string()))
}
pub(super) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes)
        .map_err(|e| AgentError::Storage(format!("invalid stored Timeline JSON: {e}")))
}
pub(super) fn encode_id(id: &str) -> (bool, Vec<u8>) {
    if let Ok(uuid) = uuid::Uuid::parse_str(id)
        && uuid.hyphenated().to_string() == id
    {
        return (true, uuid.as_bytes().to_vec());
    }
    (false, id.as_bytes().to_vec())
}
pub(super) fn decode_id(uuid: bool, bytes: &[u8]) -> Result<String> {
    if uuid {
        return uuid::Uuid::from_slice(bytes)
            .map(|id| id.to_string())
            .map_err(|_| AgentError::Storage("invalid stored binary event id".into()));
    }
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| AgentError::Storage("invalid stored historical event id".into()))
}
pub(super) const RECORDS: &str = "SELECT e.uuid_id,e.event_id,e.sequence,e.batch_end,e.created_at,e.tags,e.parent_call_id,e.trace,p.body,e.request_refs::text FROM timeline_events e JOIN timeline_payloads p USING(session_id,branch_id,sequence)";
fn refs(row: &Row, index: usize) -> Result<request::Refs> {
    Ok(row
        .get::<_, Option<&str>>(index)
        .map(|text| decode(text.as_bytes()))
        .transpose()?
        .unwrap_or_default())
}

pub(super) async fn records(
    client: &impl GenericClient,
    session: &str,
    segments: &[Vec<Row>],
    bodies: bool,
    traces: bool,
) -> Result<Vec<Vec<StoredEvent>>> {
    let lists = segments
        .iter()
        .map(|rows| {
            rows.iter()
                .map(|row| refs(row, 9))
                .collect::<Result<Vec<_>>>()
        })
        .collect::<Result<Vec<_>>>()?;
    let roots = lists
        .iter()
        .flatten()
        .flat_map(|refs| refs.iter().enumerate())
        .filter(|(i, _)| if *i == 0 { bodies } else { traces })
        .filter_map(|(_, r)| r.as_ref())
        .flat_map(request::roots)
        .collect();
    let contents = request::Contents::load(client, session, roots).await?;
    segments
        .iter()
        .zip(lists)
        .map(|(rows, lists)| {
            rows.iter()
                .zip(lists)
                .map(|(row, refs)| record(row, &refs, &contents, bodies, traces))
                .collect()
        })
        .collect()
}
fn record(
    row: &Row,
    refs: &request::Refs,
    contents: &request::Contents,
    bodies: bool,
    traces: bool,
) -> Result<StoredEvent> {
    let text = |bytes: &[u8]| {
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| AgentError::Storage("invalid Timeline text".into()))
    };
    let mut kind = decode(row.get(8))?;
    if bodies {
        contents.restore(&mut kind, refs.first().and_then(Option::as_ref))?;
    }
    let mut trace = None;
    if traces {
        trace = row.get::<_, Option<&[u8]>>(7).map(decode).transpose()?;
        contents.trace(trace.as_mut(), refs)?;
    }
    Ok(StoredEvent {
        event: Arc::new(AgentEvent {
            id: decode_id(row.get(0), row.get(1))?,
            sequence: row.get::<_, i64>(2) as u64,
            create_at: row.get::<_, i64>(4) as u64,
            tags: row.get::<_, Option<&[u8]>>(5).map(decode).transpose()?,
            parent_call_id: row.get::<_, Option<&[u8]>>(6).map(text).transpose()?,
            kind,
        }),
        trace,
        batch_end: row.get::<_, i64>(3) as u64,
    })
}
async fn range(
    client: &impl GenericClient,
    key: &TimelineKey,
    from: i64,
    through: i64,
) -> Result<Vec<Row>> {
    let sql = format!(
        "{RECORDS} WHERE e.session_id=$1 AND e.branch_id=$2 AND e.sequence BETWEEN $3 AND $4 ORDER BY e.sequence"
    );
    client
        .query(&sql, &[&key.session_id, &key.branch_id, &from, &through])
        .await
        .map_err(db_error)
}
pub(crate) async fn insert_root(tx: &Transaction<'_>, id: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO timeline_branches(session_id,branch_id) VALUES($1,'main')",
        &[&id],
    )
    .await
    .map_err(db_error)?;
    Ok(())
}
const EVENT_COLUMNS: &str = "branch_id, sequence, batch_end, event_id, uuid_id, kind, created_at,
    tags, parent_call_id, trace, context_render, context_state, request_id, turn_id, call_id,
    nested_call_id, input_id, submission_id, task_id, op_event_id, call_event_id, approval_id,
    request_event_id, source_call_id, source_operation_id, source_request_id,
    epoch, source_branch, source_sequence, is_activity, preview, default_branch, request_refs";
static INSERT_EVENTS: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "WITH rows AS (
         SELECT * FROM UNNEST(
             $3::bigint[],$4::bigint[],$5::bytea[],$6::boolean[],$7::text[],$8::bigint[],
             $9::bytea[],$10::bytea[],$11::bytea[],$12::boolean[],$13::boolean[],
             $14::bytea[],$15::bytea[],$16::bytea[],$17::bytea[],$18::bytea[],
             $19::bytea[],$20::bytea[],$21::bytea[],$22::bytea[],$23::bytea[],
             $24::bytea[],$25::bytea[],$26::bytea[],$27::bytea[],$28::bytea[],
             $29::text[],$30::text[],$31::boolean[],$32::bytea[],$33::text[],
             $34::smallint[],$35::bytea[],$36::text[]
         ) AS r(
             sequence,batch_end,event_id,uuid_id,kind,created_at,
             tags,parent_call_id,trace,context_render,context_state,
             request_id,turn_id,call_id,nested_call_id,input_id,
             submission_id,task_id,op_event_id,call_event_id,approval_id,
             request_event_id,source_call_id,source_operation_id,source_request_id,
             epoch,source_branch,source_sequence,is_activity,preview,default_branch,
             source,body,request_refs
         )), header AS (
         INSERT INTO timeline_events(session_id,{EVENT_COLUMNS})
         SELECT $1,$2,r.sequence,r.batch_end,r.event_id,r.uuid_id,r.kind,r.created_at,
                r.tags,r.parent_call_id,r.trace,r.context_render,r.context_state,
                r.request_id,r.turn_id,r.call_id,r.nested_call_id,r.input_id,
                r.submission_id,r.task_id,r.op_event_id,r.call_event_id,r.approval_id,
                r.request_event_id,r.source_call_id,r.source_operation_id,r.source_request_id,
                r.epoch,r.source_branch::numeric,r.source_sequence::numeric,r.is_activity,
                r.preview,r.default_branch,r.request_refs::jsonb
         FROM rows r
         RETURNING sequence)
         INSERT INTO timeline_payloads(session_id,branch_id,sequence,source,body)
         SELECT $1,$2,h.sequence,r.source,r.body
         FROM header h JOIN rows r ON r.sequence=h.sequence"
    )
});

pub(super) fn numeric_literal(number: &serde_json::Number) -> String {
    if number.is_f64()
        && let Some(value) = number.as_f64()
        && value.fract() == 0.0
    {
        format!("{value:.0}")
    } else {
        number.to_string()
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct EventHeaders {
    request_id: Option<Vec<u8>>,
    turn_id: Option<Vec<u8>>,
    call_id: Option<Vec<u8>>,
    nested_call_id: Option<Vec<u8>>,
    input_id: Option<Vec<u8>>,
    submission_id: Option<Vec<u8>>,
    task_id: Option<Vec<u8>>,
    op_event_id: Option<Vec<u8>>,
    call_event_id: Option<Vec<u8>>,
    approval_id: Option<Vec<u8>>,
    request_event_id: Option<Vec<u8>>,
    source_call_id: Option<Vec<u8>>,
    source_operation_id: Option<Vec<u8>>,
    source_request_id: Option<Vec<u8>>,
    epoch: Option<Vec<u8>>,
    source_branch: Option<String>,
    source_sequence: Option<String>,
}

impl EventHeaders {
    fn extract(kind: &EventKind) -> Self {
        let bytes = |value: &str| Some(value.as_bytes().to_vec());
        let fill_source = |h: &mut Self, source: &BranchSource| match source {
            BranchSource::Tool {
                request_id,
                call_id,
                ..
            } => {
                h.source_request_id = bytes(request_id);
                h.source_call_id = bytes(call_id);
            }
            BranchSource::Host { operation_id } | BranchSource::User { operation_id } => {
                h.source_operation_id = bytes(operation_id);
            }
        };
        let mut h = Self::default();
        match kind {
            EventKind::InputMessage(d) => {
                h.submission_id = d.submission_id.as_deref().and_then(bytes);
            }
            EventKind::InputApplied(d) => h.input_id = bytes(&d.input_id),
            EventKind::InputConsumed(d) => h.input_id = bytes(&d.input_id),
            EventKind::InputWithdraw(d) => h.input_id = bytes(&d.input_id),
            EventKind::InputDeleted(d) => h.input_id = bytes(&d.input_id),
            EventKind::ApprovalRequest(d) => {
                h.approval_id = bytes(&d.approval_id);
                match &d.source {
                    ApprovalSource::Tool {
                        request_id,
                        call_id,
                        ..
                    } => {
                        h.source_request_id = bytes(request_id);
                        h.source_call_id = bytes(call_id);
                    }
                    ApprovalSource::Host { operation_id }
                    | ApprovalSource::User { operation_id } => {
                        h.source_operation_id = bytes(operation_id);
                    }
                    ApprovalSource::Turn { .. } => {}
                }
            }
            EventKind::ApprovalRespond(d) => h.approval_id = bytes(&d.approval_id),
            EventKind::ApprovalCancelled(d) => h.approval_id = bytes(&d.approval_id),
            EventKind::ExecStarted(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
                h.call_id = bytes(&d.call_id);
                h.task_id = bytes(&d.task_id);
            }
            EventKind::ExecEnded(d) => h.task_id = bytes(&d.task_id),
            EventKind::TurnStart(d) => h.turn_id = bytes(&d.turn_id),
            EventKind::TurnEnd(d) => h.turn_id = bytes(&d.turn_id),
            EventKind::ContextPrepare(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::ContextCompactionStart(d) => {
                h.turn_id = d.turn_id.as_deref().and_then(bytes);
                h.request_id = d.request_id.as_deref().and_then(bytes);
            }
            EventKind::ContextCompaction(d) => {
                h.turn_id = d.turn_id.as_deref().and_then(bytes);
                h.request_id = d.request_id.as_deref().and_then(bytes);
            }
            EventKind::ContextBudget(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::ModelCall(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::ModelUsage(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::ModelStart(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::Thinking(d) | EventKind::Text(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::ToolUseStart(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
                h.call_id = bytes(&d.call_id);
            }
            EventKind::ToolUse(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
                h.nested_call_id = bytes(&d.call.id);
            }
            EventKind::ProviderTool(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::Source(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::ModelContent(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::ModelOutputEnd(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::ToolCall(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
            }
            EventKind::ToolStart(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
                h.call_event_id = bytes(&d.call_event_id);
                h.call_id = bytes(&d.call_id);
            }
            EventKind::ToolCompleted(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
                h.call_id = bytes(&d.call_id);
                h.call_event_id = bytes(&d.call_event_id);
            }
            EventKind::ToolResult(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
                h.call_event_id = d.call_event_id.as_deref().and_then(bytes);
            }
            EventKind::BranchCreate(d) => fill_source(&mut h, &d.source),
            EventKind::BranchEnd(d) => fill_source(&mut h, &d.source),
            EventKind::BranchEnded(d) => fill_source(&mut h, &d.source),
            EventKind::BranchDefault(d) => fill_source(&mut h, &d.source),
            EventKind::CollaborationRequest(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
                h.call_id = bytes(&d.call_id);
            }
            EventKind::CollaborationCancel(d) | EventKind::CollaborationClose(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
                h.call_id = bytes(&d.call_id);
            }
            EventKind::CollaborationMessage(d) => {
                h.turn_id = bytes(&d.turn_id);
                h.request_id = bytes(&d.request_id);
                h.call_id = bytes(&d.call_id);
            }
            EventKind::CollaborationDelivered(d) => h.op_event_id = bytes(&d.op_event_id),
            EventKind::CollaborationResult(d) => h.request_event_id = bytes(&d.request_event_id),
            EventKind::StopInterrupt(_)
            | EventKind::PermissionChanged(_)
            | EventKind::PromptChanged(_)
            | EventKind::PromptConfigureRequest(_)
            | EventKind::PromptConfigureResult(_)
            | EventKind::ContextConfigured(_)
            | EventKind::ContextScope(_)
            | EventKind::ContextCompact(_)
            | EventKind::BranchStart(_)
            | EventKind::BranchResume(_)
            | EventKind::BranchCreateFailed(_)
            | EventKind::SessionForked(_) => {}
            EventKind::Extension(ext) => {
                let data = ext.data();
                let str_field = |value: &serde_json::Value, key: &str| {
                    value
                        .get(key)
                        .and_then(serde_json::Value::as_str)
                        .and_then(bytes)
                };
                h.request_id = str_field(data, "request_id");
                h.turn_id = str_field(data, "turn_id");
                h.call_id = str_field(data, "call_id");
                h.nested_call_id = data.get("call").and_then(|c| str_field(c, "id"));
                h.input_id = str_field(data, "input_id");
                h.submission_id = str_field(data, "submission_id");
                h.task_id = str_field(data, "task_id");
                h.op_event_id = str_field(data, "op_event_id");
                h.call_event_id = str_field(data, "call_event_id");
                h.approval_id = str_field(data, "approval_id");
                h.request_event_id = str_field(data, "request_event_id");
                if let Some(source) = data.get("source") {
                    h.source_call_id = str_field(source, "call_id");
                    h.source_operation_id = str_field(source, "operation_id");
                    h.source_request_id = str_field(source, "request_id");
                }
                h.epoch = str_field(data, "epoch");
                if let Some(at) = data.get("current").and_then(|c| c.get("at")) {
                    h.source_branch = at
                        .get("branch")
                        .and_then(serde_json::Value::as_number)
                        .map(numeric_literal);
                    h.source_sequence = at
                        .get("sequence")
                        .and_then(serde_json::Value::as_number)
                        .map(numeric_literal);
                }
            }
        }
        h
    }
}

async fn insert_events(
    tx: &Transaction<'_>,
    key: &TimelineKey,
    events: &[StoredEvent],
    packed: Vec<request::Payload>,
) -> Result<()> {
    let n = events.len();
    let mut sequences = Vec::with_capacity(n);
    let mut batch_ends = Vec::with_capacity(n);
    let mut event_ids = Vec::with_capacity(n);
    let mut uuid_ids = Vec::with_capacity(n);
    let mut kinds: Vec<String> = Vec::with_capacity(n);
    let mut created_ats = Vec::with_capacity(n);
    let mut tags = Vec::with_capacity(n);
    let mut parent_call_ids = Vec::with_capacity(n);
    let mut traces = Vec::with_capacity(n);
    let mut context_renders = Vec::with_capacity(n);
    let mut context_states = Vec::with_capacity(n);
    let mut request_ids = Vec::with_capacity(n);
    let mut turn_ids = Vec::with_capacity(n);
    let mut call_ids = Vec::with_capacity(n);
    let mut nested_call_ids = Vec::with_capacity(n);
    let mut input_ids = Vec::with_capacity(n);
    let mut submission_ids = Vec::with_capacity(n);
    let mut task_ids = Vec::with_capacity(n);
    let mut op_event_ids = Vec::with_capacity(n);
    let mut call_event_ids = Vec::with_capacity(n);
    let mut approval_ids = Vec::with_capacity(n);
    let mut request_event_ids = Vec::with_capacity(n);
    let mut source_call_ids = Vec::with_capacity(n);
    let mut source_operation_ids = Vec::with_capacity(n);
    let mut source_request_ids = Vec::with_capacity(n);
    let mut epochs = Vec::with_capacity(n);
    let mut source_branches = Vec::with_capacity(n);
    let mut source_sequences = Vec::with_capacity(n);
    let mut is_activities = Vec::with_capacity(n);
    let mut previews = Vec::with_capacity(n);
    let mut default_branches: Vec<Option<String>> = Vec::with_capacity(n);
    let mut sources = Vec::with_capacity(n);
    let mut payloads = Vec::with_capacity(n);
    let mut request_refs = Vec::with_capacity(n);
    let mut created_branches = Vec::new();

    for (r, packed) in events.iter().zip(packed) {
        let event = &r.event;
        let (uuid, id) = encode_id(&event.id);
        let source: i16 = match event.kind {
            EventKind::InputMessage(_) => 1,
            EventKind::Thinking(_)
            | EventKind::Text(_)
            | EventKind::ModelContent(_)
            | EventKind::ToolUseStart(_)
            | EventKind::ToolUse(_) => 2,
            EventKind::ToolResult(_) | EventKind::ToolCompleted(_) => 3,
            _ => 0,
        };
        let headers = EventHeaders::extract(&event.kind);
        let default = match &event.kind {
            EventKind::BranchDefault(d) => Some(d.branch.clone()),
            EventKind::SessionForked(_) => Some(ROOT_BRANCH_ID.to_owned()),
            _ => None,
        };
        let sequence = integer(event.sequence)?;
        let (render, state) = event.context_flags();
        if let EventKind::BranchCreate(data) = &event.kind {
            let point = match data.at {
                BranchCreateAt::Create {} => sequence,
                BranchCreateAt::Sequence { sequence } => integer(sequence)?,
            };
            let title =
                dim_agent_types::branch_title(data.title.as_deref(), &data.prompt).into_bytes();
            created_branches.push((data.branch.as_str(), point, sequence, title));
        }
        sequences.push(sequence);
        batch_ends.push(integer(r.batch_end)?);
        event_ids.push(id);
        uuid_ids.push(uuid);
        kinds.push(event.kind.key().to_owned());
        created_ats.push(integer(event.create_at)?);
        tags.push(event.tags.as_ref().map(encode).transpose()?);
        parent_call_ids.push(
            event
                .parent_call_id
                .as_deref()
                .map(|s| s.as_bytes().to_vec()),
        );
        traces.push(packed.trace);
        context_renders.push(render);
        context_states.push(state);
        request_ids.push(headers.request_id);
        turn_ids.push(headers.turn_id);
        call_ids.push(headers.call_id);
        nested_call_ids.push(headers.nested_call_id);
        input_ids.push(headers.input_id);
        submission_ids.push(headers.submission_id);
        task_ids.push(headers.task_id);
        op_event_ids.push(headers.op_event_id);
        call_event_ids.push(headers.call_event_id);
        approval_ids.push(headers.approval_id);
        request_event_ids.push(headers.request_event_id);
        source_call_ids.push(headers.source_call_id);
        source_operation_ids.push(headers.source_operation_id);
        source_request_ids.push(headers.source_request_id);
        epochs.push(headers.epoch);
        source_branches.push(headers.source_branch);
        source_sequences.push(headers.source_sequence);
        is_activities.push(super::super::catalog::activity(&event.kind));
        previews.push(catalog::event_preview(event));
        default_branches.push(default);
        sources.push(source);
        payloads.push(packed.body);
        request_refs.push(packed.refs);
    }

    tx.execute(
        INSERT_EVENTS.as_str(),
        &[
            &key.session_id,
            &key.branch_id,
            &sequences,
            &batch_ends,
            &event_ids,
            &uuid_ids,
            &kinds,
            &created_ats,
            &tags,
            &parent_call_ids,
            &traces,
            &context_renders,
            &context_states,
            &request_ids,
            &turn_ids,
            &call_ids,
            &nested_call_ids,
            &input_ids,
            &submission_ids,
            &task_ids,
            &op_event_ids,
            &call_event_ids,
            &approval_ids,
            &request_event_ids,
            &source_call_ids,
            &source_operation_ids,
            &source_request_ids,
            &epochs,
            &source_branches,
            &source_sequences,
            &is_activities,
            &previews,
            &default_branches,
            &sources,
            &payloads,
            &request_refs,
        ],
    )
    .await
    .map_err(db_error)?;
    for (branch, point, sequence, title) in created_branches {
        tx.execute(
            "INSERT INTO timeline_branches(session_id,branch_id,parent,branch_point,create_anchor,title) VALUES($1,$2,$3,$4,$5,$6)",
            &[&key.session_id, &branch, &key.branch_id, &point, &sequence, &title],
        )
        .await
        .map_err(db_error)?;
    }
    Ok(())
}

pub(crate) async fn append_batch(
    tx: &Transaction<'_>,
    key: &TimelineKey,
    events: &[StoredEvent],
) -> Result<()> {
    let row=tx.query_one("SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id=$2 FOR UPDATE",&[&key.session_id,&key.branch_id]).await.map_err(db_error)?;
    let head = row.get::<_, i64>(0) as u64;
    let Some(first) = events.first().map(|r| r.event.sequence) else {
        return Ok(());
    };
    let last = events.last().unwrap().event.sequence;
    let mut end = 0;
    for (expected, r) in (first..).zip(events) {
        if expected != r.event.sequence
            || first == 0
            || r.batch_end < expected
            || r.batch_end > last
            || (end >= expected && r.batch_end != end)
        {
            return Err(AgentError::Storage(
                "invalid Timeline batch interval".into(),
            ));
        }
        end = r.batch_end;
    }
    if first <= head {
        let rows = range(tx, key, integer(first)?, integer(last)?).await?;
        let committed = records(tx, &key.session_id, &[rows], true, true).await?;
        if encode(&committed[0])? != encode(&events)? {
            return Err(AgentError::Storage(
                "conflicting replay of a committed Timeline batch".into(),
            ));
        }
        return Ok(());
    }
    if first != head + 1 {
        return Err(AgentError::Storage(
            "Timeline sequence is not contiguous".into(),
        ));
    }
    let mut content = request::Batch::default();
    let payloads = events
        .iter()
        .map(|r| content.pack(&r.event.kind, r.trace.as_ref()))
        .collect::<Result<Vec<_>>>()?;
    content.write(tx, &key.session_id).await?;
    insert_events(tx, key, events, payloads).await?;
    tx.execute(
        "UPDATE timeline_branches SET sequence=$3 WHERE session_id=$1 AND branch_id=$2",
        &[&key.session_id, &key.branch_id, &integer(last)?],
    )
    .await
    .map_err(db_error)?;
    catalog::after_append(tx, key, events).await
}

async fn batch_end_at(
    client: &impl GenericClient,
    key: &TimelineKey,
    sequence: u64,
) -> Result<u64> {
    if sequence == 0 {
        return Ok(0);
    }
    client.query_opt("SELECT batch_end FROM timeline_events WHERE session_id=$1 AND branch_id=$2 AND sequence=$3",&[&key.session_id,&key.branch_id,&integer(sequence)?]).await.map_err(db_error)?.map(|r|r.get::<_,i64>(0) as u64).ok_or_else(||AgentError::Storage(format!("Timeline has no sequence {sequence}")))
}
async fn check_end(client: &impl GenericClient, key: &TimelineKey, sequence: u64) -> Result<()> {
    if batch_end_at(client, key, sequence).await? != sequence {
        return Err(AgentError::InvalidInput(format!(
            "sequence {sequence} is inside an atomic batch"
        )));
    }
    Ok(())
}
pub(crate) async fn save_snapshot(
    tx: &Transaction<'_>,
    key: &TimelineKey,
    snapshot: &RecoverySnapshot,
) -> Result<()> {
    let (uuid, id) = encode_id(&snapshot.event_id);
    let saved=tx.execute("INSERT INTO timeline_snapshots(session_id,branch_id,sequence,interpreter,state) SELECT session_id,branch_id,sequence,$4,$5 FROM timeline_events WHERE session_id=$1 AND branch_id=$2 AND sequence=$3 AND uuid_id=$6 AND event_id=$7 ON CONFLICT(session_id,branch_id,interpreter,sequence) DO UPDATE SET state=EXCLUDED.state",&[&key.session_id,&key.branch_id,&integer(snapshot.sequence)?,&snapshot.interpreter,&snapshot.state.as_bytes(),&uuid,&id]).await.map_err(db_error)?;
    if saved != 1 {
        return Err(AgentError::Storage(
            "snapshot anchor is not the identified event".into(),
        ));
    }
    Ok(())
}
pub(crate) async fn fork_timeline(
    tx: &Transaction<'_>,
    source: &str,
    dest: &str,
    through: u64,
) -> Result<()> {
    let key = TimelineKey {
        session_id: source.into(),
        branch_id: ROOT_BRANCH_ID.into(),
    };
    let cut = integer(through)?;
    let head: i64 = tx
        .query_one(
            "SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id='main'",
            &[&source],
        )
        .await
        .map_err(db_error)?
        .get(0);
    if cut > head {
        return Err(AgentError::InvalidInput(
            "fork cut exceeds branch head".into(),
        ));
    }
    check_end(tx, &key, through).await?;
    request::copy(tx, source, dest, cut).await?;
    for (table, cols) in [
        ("timeline_events", EVENT_COLUMNS),
        ("timeline_payloads", "branch_id,sequence,source,body"),
        ("timeline_snapshots", "branch_id,sequence,interpreter,state"),
    ] {
        tx.execute(&format!("INSERT INTO {table}(session_id,{cols}) SELECT $2,{cols} FROM {table} WHERE session_id=$1 AND branch_id='main' AND sequence<=$3"),&[&source,&dest,&cut]).await.map_err(db_error)?;
    }
    tx.execute("INSERT INTO timeline_branches(session_id,branch_id,parent,branch_point,create_anchor,title) SELECT $2,branch_id,parent,branch_point,create_anchor,title FROM timeline_branches WHERE session_id=$1 AND parent='main' AND create_anchor<=$3",&[&source,&dest,&cut]).await.map_err(db_error)?;
    if through > 0 {
        tx.execute(
            "UPDATE timeline_branches SET sequence=$2 WHERE session_id=$1 AND branch_id='main'",
            &[&dest, &cut],
        )
        .await
        .map_err(db_error)?;
        let next = through + 1;
        append_batch(
            tx,
            &TimelineKey {
                session_id: dest.into(),
                ..key
            },
            &[StoredEvent {
                event: Arc::new(AgentEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    sequence: next,
                    create_at: dim_agent_runtime::core::unix_millis(),
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::SessionForked(SessionForkedData {}),
                }),
                trace: None,
                batch_end: next,
            }],
        )
        .await?;
    }
    Ok(())
}

async fn range_page(
    client: &impl GenericClient,
    key: &TimelineKey,
    after: i64,
    through: i64,
) -> Result<Vec<Row>> {
    let sql = format!(
        "{RECORDS} WHERE e.session_id=$1 AND e.branch_id=$2 AND e.sequence>$3 AND e.sequence<=$4 ORDER BY e.sequence LIMIT 256"
    );
    client
        .query(&sql, &[&key.session_id, &key.branch_id, &after, &through])
        .await
        .map_err(db_error)
}

pub(crate) async fn fork_branch_timeline(
    tx: &Transaction<'_>,
    source: &str,
    dest: &str,
    segments: &[(String, u64)],
    facts: &crate::storage::fork_chain::ForkFacts,
) -> Result<()> {
    request::copy_chain(tx, source, dest, segments).await?;
    let key = TimelineKey {
        session_id: dest.into(),
        branch_id: ROOT_BRANCH_ID.into(),
    };
    let mut flattener = crate::storage::fork_chain::Flattener::new(segments, facts.clone())?;
    let mut pending: Vec<crate::storage::fork_chain::FlatEvent> = Vec::new();
    let mut sources: std::collections::BTreeMap<usize, (Option<String>, Option<Vec<u8>>)> =
        std::collections::BTreeMap::new();
    let mut flat_records: Vec<StoredEvent> = Vec::new();
    let mut flat_payloads: Vec<request::Payload> = Vec::new();
    let mut counter = 0usize;
    for (branch, through) in segments {
        let source_key = TimelineKey {
            session_id: source.into(),
            branch_id: branch.clone(),
        };
        let through = integer(*through)?;
        let mut after = 0i64;
        while after < through {
            let rows = range_page(tx, &source_key, after, through).await?;
            if rows.is_empty() {
                break;
            }
            let mut refs = Vec::with_capacity(rows.len());
            let mut traces = Vec::with_capacity(rows.len());
            let mut sequences = Vec::with_capacity(rows.len());
            for row in &rows {
                refs.push(row.get::<_, Option<&str>>(9).map(str::to_owned));
                traces.push(row.get::<_, Option<Vec<u8>>>(7));
                sequences.push(row.get::<_, i64>(2));
            }
            let events = records(tx, source, &[rows], false, false).await?;
            let events = events.into_iter().next().unwrap_or_default();
            for ((event, refs), trace) in events.into_iter().zip(refs).zip(traces) {
                let index = counter;
                counter += 1;
                let batch_end = event.batch_end;
                let event = Arc::unwrap_or_clone(event.event);
                sources.insert(index, (refs, trace));
                flattener.push(
                    branch,
                    crate::storage::fork_chain::ChainEvent {
                        index: Some(index),
                        id: event.id,
                        sequence: event.sequence,
                        create_at: event.create_at,
                        tags: event.tags,
                        parent_call_id: event.parent_call_id,
                        kind: event.kind,
                    },
                    batch_end,
                    &mut pending,
                )?;
                for flat in pending.drain(..) {
                    let (record, payload) = flat_event(flat, &mut sources)?;
                    flat_records.push(record);
                    flat_payloads.push(payload);
                }
                for index in flattener.take_dropped() {
                    sources.remove(&index);
                }
            }
            flush_flat_events(tx, &key, &mut flat_records, &mut flat_payloads).await?;
            after = *sequences.last().unwrap_or(&after);
        }
    }
    let head = flattener.finish(&mut pending)?;
    for flat in pending.drain(..) {
        let (record, payload) = flat_event(flat, &mut sources)?;
        flat_records.push(record);
        flat_payloads.push(payload);
    }
    flush_flat_events(tx, &key, &mut flat_records, &mut flat_payloads).await?;
    tx.execute(
        "UPDATE timeline_branches SET sequence=$2 WHERE session_id=$1 AND branch_id='main'",
        &[&dest, &integer(head)?],
    )
    .await
    .map_err(db_error)?;
    Ok(())
}

async fn flush_flat_events(
    tx: &Transaction<'_>,
    key: &TimelineKey,
    records: &mut Vec<StoredEvent>,
    payloads: &mut Vec<request::Payload>,
) -> Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let payloads = std::mem::take(payloads);
    insert_events(tx, key, records, payloads).await?;
    records.clear();
    Ok(())
}

fn flat_event(
    flat: crate::storage::fork_chain::FlatEvent,
    sources: &mut std::collections::BTreeMap<usize, (Option<String>, Option<Vec<u8>>)>,
) -> Result<(StoredEvent, request::Payload)> {
    let payload = match flat.index {
        Some(index) => {
            let (refs, trace) = sources
                .remove(&index)
                .ok_or_else(|| AgentError::Storage("fork event source is missing".into()))?;
            request::Payload {
                body: encode(&flat.event.kind)?,
                trace,
                refs,
            }
        }
        None => request::Payload {
            body: encode(&flat.event.kind)?,
            trace: None,
            refs: None,
        },
    };
    let record = StoredEvent {
        event: Arc::new(flat.event),
        trace: None,
        batch_end: flat.batch_end,
    };
    Ok((record, payload))
}

impl PostgresTimelineStore {
    pub(in crate::storage) async fn query_at_head(
        &self,
        key: &TimelineKey,
        query: &QuerySpec,
        page: Option<&QueryPage>,
    ) -> Result<dim_agent_runtime::TimelineQueryReply> {
        super::query::execute_at_head(&self.db, key, query, page).await
    }
}

impl TimelineStore for PostgresTimelineStore {
    fn query<'a>(
        &'a self,
        scope: &'a TimelineReadScope,
        query: &'a QuerySpec,
        page: Option<&'a QueryPage>,
    ) -> BoxFuture<'a, Result<QueryResult>> {
        Box::pin(super::query::execute(&self.db, scope, query, page))
    }
    fn create_session<'a>(
        &'a self,
        id: &'a str,
        config: &'a SessionConfig,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let config =
                serde_json::to_string(config).map_err(|e| AgentError::Storage(e.to_string()))?;
            let mut client = self.db.client().await?;
            let tx = client.transaction().await.map_err(db_error)?;
            session::insert_session(&self.db, &tx, id, &config, None, SessionOrigin::Unknown)
                .await?;
            tx.commit().await.map_err(db_error)
        })
    }
    fn rollback_session<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.writer.release(id).await?;
            let mut client = self.db.client().await?;
            let tx = client.transaction().await.map_err(db_error)?;
            session::delete_session(&tx, id, false).await?;
            tx.commit().await.map_err(db_error)?;
            self.sweep_files.notify_one();
            Ok(())
        })
    }
    fn release_session<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.writer.release(id))
    }
    fn session_config<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<SessionConfig>>> {
        Box::pin(async move {
            self.db
                .client()
                .await?
                .query_opt(
                    "SELECT config FROM agent_sessions WHERE session_id=$1",
                    &[&id],
                )
                .await
                .map_err(db_error)?
                .map(|row| decode(row.get::<_, &str>(0).as_bytes()))
                .transpose()
        })
    }
    fn branches<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<StoredBranch>>> {
        Box::pin(async move {
            let rows=self.db.client().await?.query("SELECT branch_id,parent,branch_point,create_anchor,sequence,title FROM timeline_branches WHERE session_id=$1",&[&id]).await.map_err(db_error)?;
            let mut directory = std::collections::BTreeMap::new();
            for r in rows {
                let id: String = r.get(0);
                let number = |n| r.get::<usize, Option<i64>>(n).map(|v| v as u64);
                let title = r
                    .get::<_, Option<&[u8]>>(5)
                    .map(|bytes| {
                        std::str::from_utf8(bytes).map(str::to_owned).map_err(|_| {
                            AgentError::Storage("PostgreSQL branch title is not valid UTF-8".into())
                        })
                    })
                    .transpose()?;
                directory.insert(
                    id.clone(),
                    StoredBranch {
                        info: BranchRecord {
                            id,
                            parent: r.get(1),
                            branch_point: number(2),
                            create_anchor: number(3),
                            title,
                        },
                        sequence: r.get::<_, i64>(4) as u64,
                    },
                );
            }
            super::super::timeline::validate_directory(directory)
        })
    }
    fn head<'a>(&'a self, key: &'a TimelineKey) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            Ok(self
                .db
                .client()
                .await?
                .query_one(
                    "SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id=$2",
                    &[&key.session_id, &key.branch_id],
                )
                .await
                .map_err(db_error)?
                .get::<_, i64>(0) as u64)
        })
    }
    fn append(
        &self,
        key: TimelineKey,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> Result<()> {
        self.writer.append(key, events, publish)
    }
    fn batch_end<'a>(&'a self, key: &'a TimelineKey, sequence: u64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let client = self.db.client().await?;
            check_end(&**client, key, sequence).await
        })
    }
    fn batch_end_at<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            let client = self.db.client().await?;
            batch_end_at(&**client, key, sequence).await
        })
    }
    fn trace<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<Option<TimelineTrace>>> {
        Box::pin(async move {
            let mut client = self.db.client().await?;
            let tx = client
                .build_transaction()
                .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()
                .await
                .map_err(db_error)?;
            let row=tx.query_opt("SELECT trace,request_refs::text FROM timeline_events WHERE session_id=$1 AND branch_id=$2 AND sequence=$3 AND trace IS NOT NULL",&[&key.session_id,&key.branch_id,&integer(sequence)?]).await.map_err(db_error)?;
            let Some(row) = row else { return Ok(None) };
            let refs = refs(&row, 1)?;
            let contents = request::Contents::load(
                &*tx,
                &key.session_id,
                refs.iter()
                    .skip(1)
                    .flatten()
                    .flat_map(request::roots)
                    .collect(),
            )
            .await?;
            let mut trace = decode(row.get(0))?;
            contents.trace(Some(&mut trace), &refs)?;
            tx.commit().await.map_err(db_error)?;
            Ok(Some(trace))
        })
    }
    fn save_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        snapshot: RecoverySnapshot,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut client = self.db.client().await?;
            let tx = client.transaction().await.map_err(db_error)?;
            save_snapshot(&tx, key, &snapshot).await?;
            tx.commit().await.map_err(db_error)
        })
    }
    fn latest_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        through: u64,
        interpreter: &'a str,
    ) -> BoxFuture<'a, Result<Option<RecoverySnapshot>>> {
        Box::pin(async move {
            self.db.client().await?.query_opt("SELECT s.sequence,e.uuid_id,e.event_id,s.state FROM timeline_snapshots s JOIN timeline_events e USING(session_id,branch_id,sequence) WHERE s.session_id=$1 AND s.branch_id=$2 AND s.sequence<=$3 AND s.interpreter=$4 ORDER BY s.sequence DESC LIMIT 1",&[&key.session_id,&key.branch_id,&integer(through.min(i64::MAX as u64))?,&interpreter]).await.map_err(db_error)?.map(|r|Ok(RecoverySnapshot {sequence:r.get::<_,i64>(0) as u64,event_id:decode_id(r.get(1),r.get(2))?,interpreter:interpreter.into(),state:String::from_utf8(r.get(3)).map_err(|_|AgentError::Storage("invalid snapshot state".into()))?})).transpose()
        })
    }
    fn set_branch_title<'a>(
        &'a self,
        key: &'a TimelineKey,
        title: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            dim_agent_runtime::validate_branch_title_update(&key.branch_id, title)?;
            let updated = self
                .db
                .client()
                .await?
                .execute(
                    "UPDATE timeline_branches SET title=$3 WHERE session_id=$1 AND branch_id=$2",
                    &[&key.session_id, &key.branch_id, &title.as_bytes()],
                )
                .await
                .map_err(db_error)?;
            if updated == 0 {
                return Err(AgentError::UnknownBranch(key.branch_id.clone()));
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dim_agent_types::{
        BranchCreateData, DeltaData, ExtensionEvent, InputMessageData, ProviderToolData,
        ProviderToolOutput, SourceData, SourceReference, ToolCall, ToolUseData,
    };
    use serde_json::json;

    fn expected_headers(event: &AgentEvent) -> EventHeaders {
        let string =
            |path: &str| match dim_agent_runtime::event_property(event, "main", path).unwrap() {
                dim_agent_runtime::QueryValue::Value {
                    value: serde_json::Value::String(s),
                } => Some(s.into_bytes()),
                _ => None,
            };
        let number =
            |path: &str| match dim_agent_runtime::event_property(event, "main", path).unwrap() {
                dim_agent_runtime::QueryValue::Value {
                    value: serde_json::Value::Number(n),
                } => Some(numeric_literal(&n)),
                _ => None,
            };
        EventHeaders {
            request_id: string("data.request_id"),
            turn_id: string("data.turn_id"),
            call_id: string("data.call_id"),
            nested_call_id: string("data.call.id"),
            input_id: string("data.input_id"),
            submission_id: string("data.submission_id"),
            task_id: string("data.task_id"),
            op_event_id: string("data.op_event_id"),
            call_event_id: string("data.call_event_id"),
            approval_id: string("data.approval_id"),
            request_event_id: string("data.request_event_id"),
            source_call_id: string("data.source.call_id"),
            source_operation_id: string("data.source.operation_id"),
            source_request_id: string("data.source.request_id"),
            epoch: string("data.epoch"),
            source_branch: number("data.current.at.branch"),
            source_sequence: number("data.current.at.sequence"),
        }
    }

    #[test]
    fn single_pass_header_extraction_matches_event_property_across_typed_and_extension_events() {
        let mut input = InputMessageData::text("hello", None);
        input.submission_id = Some("sub-1".into());
        let kinds = vec![
            EventKind::InputMessage(input),
            EventKind::Text(DeltaData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                delta: "delta".into(),
            }),
            EventKind::ToolUse(ToolUseData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                call: ToolCall {
                    id: "call-nested".into(),
                    name: "read".into(),
                    input: serde_json::Map::from_iter([("path".into(), json!("a.txt"))]),
                },
            }),
            EventKind::ProviderTool(ProviderToolData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                call: ProviderToolOutput {
                    call_id: "pt-call-1".into(),
                    name: "web_search".into(),
                    input: serde_json::Map::new(),
                    output: serde_json::Map::new(),
                    is_error: false,
                },
            }),
            EventKind::Source(SourceData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                source: SourceReference {
                    id: "src-1".into(),
                    url: "https://example.com".into(),
                    title: None,
                    provider_metadata: None,
                },
            }),
            EventKind::BranchCreate(BranchCreateData {
                replace: false,
                creation_key: None,
                at: BranchCreateAt::Create {},
                source: BranchSource::Tool {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_id: "c1".into(),
                },
                branch: "child".into(),
                prompt: "go".into(),
                title: None,
            }),
            EventKind::Extension(
                ExtensionEvent::new(
                    "context-usage",
                    "recovered",
                    json!({
                        "request_id": "req-ext",
                        "turn_id": 42,
                        "input_id": "inp-1",
                        "task_id": "task-1",
                        "op_event_id": "op-1",
                        "call_event_id": "ce-1",
                        "approval_id": "app-1",
                        "request_event_id": "re-1",
                        "epoch": "ep-1",
                        "source": {
                            "call_id": "sc-1",
                            "operation_id": "so-1",
                            "request_id": "sr-1"
                        },
                        "current": {
                            "at": {
                                "branch": 2,
                                "sequence": 1e20
                            }
                        }
                    }),
                )
                .unwrap(),
            ),
        ];

        for (index, kind) in kinds.into_iter().enumerate() {
            let event = AgentEvent {
                id: format!("ev-{index}"),
                sequence: (index + 1) as u64,
                create_at: 100,
                tags: None,
                parent_call_id: None,
                kind,
            };
            let extracted = EventHeaders::extract(&event.kind);
            let expected = expected_headers(&event);
            assert_eq!(extracted, expected, "mismatch on event {index}");
        }
    }

    #[tokio::test]
    async fn postgres_set_branch_title_updates_bytea_column_and_validates_inputs() {
        use deadpool_postgres::{Manager, Pool};
        use std::sync::{Mutex, OnceLock};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio_postgres::config::SslMode;
        use tokio_postgres_rustls::MakeRustlsConnect;

        fn frame(tag: u8, payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(5 + payload.len());
            out.push(tag);
            out.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
            out.extend_from_slice(payload);
            out
        }

        fn parse_bind_params(body: &[u8]) -> Vec<Vec<u8>> {
            let mut cursor = 0;
            while cursor < body.len() && body[cursor] != 0 {
                cursor += 1;
            }
            cursor += 1;
            while cursor < body.len() && body[cursor] != 0 {
                cursor += 1;
            }
            cursor += 1;
            let format_count = u16::from_be_bytes([body[cursor], body[cursor + 1]]) as usize;
            cursor += 2 + format_count * 2;
            let param_count = u16::from_be_bytes([body[cursor], body[cursor + 1]]) as usize;
            cursor += 2;
            let mut params = Vec::with_capacity(param_count);
            for _ in 0..param_count {
                let len = i32::from_be_bytes([
                    body[cursor],
                    body[cursor + 1],
                    body[cursor + 2],
                    body[cursor + 3],
                ]) as usize;
                cursor += 4;
                params.push(body[cursor..cursor + len].to_vec());
                cursor += len;
            }
            params
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured_sql = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_params = Arc::new(Mutex::new(Vec::<Vec<Vec<u8>>>::new()));
        let sql_log = captured_sql.clone();
        let params_log = captured_params.clone();

        let server = tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut hdr = [0u8; 8];
            if socket.read_exact(&mut hdr).await.is_err() {
                return;
            }
            let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
            let mut startup = vec![0u8; len.saturating_sub(8)];
            if socket.read_exact(&mut startup).await.is_err() {
                return;
            }
            let mut ready = Vec::new();
            ready.extend_from_slice(&[b'R', 0, 0, 0, 8, 0, 0, 0, 0]);
            ready.extend_from_slice(&[b'K', 0, 0, 0, 12, 0, 0, 0, 7, 0, 0, 0, 9]);
            ready.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
            if socket.write_all(&ready).await.is_err() {
                return;
            }

            let mut last_branch = Vec::new();
            loop {
                let mut msg = [0u8; 5];
                if socket.read_exact(&mut msg).await.is_err() {
                    break;
                }
                let tag = msg[0];
                let body_len =
                    u32::from_be_bytes([msg[1], msg[2], msg[3], msg[4]]).saturating_sub(4) as usize;
                let mut body = vec![0u8; body_len];
                if socket.read_exact(&mut body).await.is_err() {
                    break;
                }
                let mut out = Vec::new();
                match tag {
                    b'P' => {
                        let mut parts = body.split(|&b| b == 0);
                        let _name = parts.next();
                        let sql = String::from_utf8_lossy(parts.next().unwrap_or(&[])).into_owned();
                        sql_log.lock().unwrap().push(sql);
                        out.extend_from_slice(&frame(b'1', &[]));
                    }
                    b'D' => {
                        let mut pdesc = Vec::new();
                        pdesc.extend_from_slice(&3i16.to_be_bytes());
                        for oid in [25u32, 25u32, 17u32] {
                            pdesc.extend_from_slice(&oid.to_be_bytes());
                        }
                        out.extend_from_slice(&frame(b't', &pdesc));
                        out.extend_from_slice(&frame(b'n', &[]));
                    }
                    b'B' => {
                        let params = parse_bind_params(&body);
                        last_branch = params.get(1).cloned().unwrap_or_default();
                        params_log.lock().unwrap().push(params);
                        out.extend_from_slice(&frame(b'2', &[]));
                    }
                    b'E' => {
                        let tag = if last_branch == b"child-1" {
                            b"UPDATE 1\0"
                        } else {
                            b"UPDATE 0\0"
                        };
                        out.extend_from_slice(&frame(b'C', tag));
                    }
                    b'S' => out.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']),
                    b'X' => break,
                    _ => {}
                }
                if !out.is_empty() && socket.write_all(&out).await.is_err() {
                    break;
                }
            }
        });

        let mut config: tokio_postgres::Config =
            format!("postgres://dim@127.0.0.1:{port}/dim?sslmode=disable")
                .parse()
                .unwrap();
        config.ssl_mode(SslMode::Disable);
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = MakeRustlsConnect::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
        );
        let pool = Pool::builder(Manager::new(config, tls.clone()))
            .build()
            .unwrap();
        let storage = Arc::new(PostgresStorage {
            pool,
            tls,
            store_id: "test-store".into(),
            initialized: OnceLock::new(),
            round_trip: Duration::from_millis(1),
            output_root: OnceLock::new(),
            launch_flights: Default::default(),
        });
        let store = PostgresTimelineStore::new(storage);

        assert!(matches!(
            store
                .set_branch_title(
                    &TimelineKey {
                        session_id: "s1".into(),
                        branch_id: "main".into(),
                    },
                    "forbidden"
                )
                .await,
            Err(AgentError::InvalidInput(_))
        ));
        assert!(matches!(
            store
                .set_branch_title(
                    &TimelineKey {
                        session_id: "s1".into(),
                        branch_id: "child-1".into(),
                    },
                    "bad\nline"
                )
                .await,
            Err(AgentError::InvalidInput(_))
        ));

        store
            .set_branch_title(
                &TimelineKey {
                    session_id: "s1".into(),
                    branch_id: "child-1".into(),
                },
                "Renamed UTF-8 标题",
            )
            .await
            .unwrap();

        assert!(matches!(
            store
                .set_branch_title(
                    &TimelineKey {
                        session_id: "s1".into(),
                        branch_id: "missing".into(),
                    },
                    "valid"
                )
                .await,
            Err(AgentError::UnknownBranch(ref branch)) if branch == "missing"
        ));

        let sql = captured_sql.lock().unwrap().clone();
        assert!(
            sql.iter().any(|q| q
                == "UPDATE timeline_branches SET title=$3 WHERE session_id=$1 AND branch_id=$2"),
            "{sql:?}"
        );
        let params = captured_params.lock().unwrap().clone();
        assert_eq!(params.len(), 2);
        assert_eq!(params[0][0], b"s1");
        assert_eq!(params[0][1], b"child-1");
        assert_eq!(params[0][2], "Renamed UTF-8 标题".as_bytes());
        assert_eq!(params[1][1], b"missing");

        store.shutdown().await.unwrap();
        server.abort();
    }
}
