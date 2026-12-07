use super::{arrays, sqlite::error};
use dim_agent_runtime::core::TraceStep;
use dim_agent_runtime::{QueryValue, Result, StoredEvent, TimelineTrace, project_property};
use dim_agent_types::{
    AgentEvent, EventDraft, EventKind, Message, ModelCapabilitySnapshot, ModelRequest,
    ProviderResponseOutput, SystemPrompt, ToolDefinition,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};

/// Serialized UTF-8 JSON byte threshold above which SQLite externalizes a
/// `ProviderResponseOutput` into `timeline_content` (`kind = 'response-output'`).
pub(super) const RESPONSE_OUTPUT_THRESHOLD: usize = 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WireEvent {
    pub event: Value,
    refs: Option<Refs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<arrays::Reference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_output: Option<String>,
    trace: Option<WireTrace>,
    pub batch_end: u64,
}
/// The content a request record references: one reference per message
/// (format v16, still read) or its message list (v17, written).
#[derive(Serialize)]
#[serde(untagged)]
enum Refs {
    Messages(References),
    List(ListReferences),
}
#[derive(Serialize)]
struct References {
    messages: Vec<String>,
    tools: Option<String>,
    system: Option<String>,
}
/// A request's messages as the list ending at node `list`, `length` nodes
/// long, `None` exactly when it has no message; `tools` and `system` as in
/// `References`.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListReferences {
    pub list: Option<String>,
    pub length: usize,
    pub tools: Option<String>,
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_snapshot: Option<String>,
}
/// A `node` content row: one message and the address of the node of the
/// message before it, `None` for a first message.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Node<P = String, M = Arc<Message>> {
    pub parent: Option<P>,
    pub message: M,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_output: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireDraft {
    event: Value,
    refs: Option<Refs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    changes: Option<arrays::Reference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_output: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireTrace {
    event_id: String,
    original: WireDraft,
    steps: Vec<WireStep>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireStep {
    handler: String,
    result: Option<WireDraft>,
}

/// The fields present tell the two shapes apart, and each rejects the
/// other's and unknown fields. Written by hand because an untagged enum
/// would copy every reference of a v16 row to try its variants.
impl<'de> Deserialize<'de> for Refs {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, Visitor};
        #[derive(Deserialize)]
        #[serde(field_identifier, rename_all = "snake_case")]
        enum Field {
            Messages,
            List,
            Length,
            Tools,
            System,
            CapabilitySnapshot,
        }
        fn set<T, E: Error>(
            slot: &mut Option<T>,
            value: T,
            name: &'static str,
        ) -> std::result::Result<(), E> {
            match slot.replace(value) {
                Some(_) => Err(E::duplicate_field(name)),
                None => Ok(()),
            }
        }
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Refs;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("request references")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Refs, A::Error> {
                let (
                    mut messages,
                    mut list,
                    mut length,
                    mut tools,
                    mut system,
                    mut capability_snapshot,
                ) = (None, None, None, None, None, None);
                while let Some(field) = map.next_key()? {
                    match field {
                        Field::Messages => set(&mut messages, map.next_value()?, "messages")?,
                        Field::List => set(&mut list, map.next_value()?, "list")?,
                        Field::Length => set(&mut length, map.next_value()?, "length")?,
                        Field::Tools => set(&mut tools, map.next_value()?, "tools")?,
                        Field::System => set(&mut system, map.next_value()?, "system")?,
                        Field::CapabilitySnapshot => set(
                            &mut capability_snapshot,
                            map.next_value()?,
                            "capability_snapshot",
                        )?,
                    }
                }
                let (tools, system, capability_snapshot) = (
                    tools.flatten(),
                    system.flatten(),
                    capability_snapshot.flatten(),
                );
                match (messages, list, length, capability_snapshot) {
                    (Some(messages), None, None, None) => Ok(Refs::Messages(References {
                        messages,
                        tools,
                        system,
                    })),
                    (None, Some(list), Some(length), capability_snapshot) => {
                        Ok(Refs::List(ListReferences {
                            list,
                            length,
                            tools,
                            system,
                            capability_snapshot,
                        }))
                    }
                    _ => Err(A::Error::custom(
                        "request references are neither messages nor a list",
                    )),
                }
            }
        }
        deserializer.deserialize_map(Fields)
    }
}

impl Refs {
    /// The content rows these references name directly, paired with each edge's
    /// expected `timeline_content.kind`; a list names its last node, which
    /// reaches the others.
    fn hashes(&self) -> Vec<(&'static str, &str)> {
        let mut out = Vec::new();
        match self {
            Refs::Messages(refs) => {
                out.extend(refs.messages.iter().map(|h| ("message", h.as_str())));
                if let Some(h) = &refs.tools {
                    out.push(("tools", h.as_str()));
                }
                if let Some(h) = &refs.system {
                    out.push(("system", h.as_str()));
                }
            }
            Refs::List(refs) => {
                if let Some(h) = &refs.list {
                    out.push(("node", h.as_str()));
                }
                if let Some(h) = &refs.tools {
                    out.push(("tools", h.as_str()));
                }
                if let Some(h) = &refs.system {
                    out.push(("system", h.as_str()));
                }
                if let Some(h) = &refs.capability_snapshot {
                    out.push(("capability-snapshot", h.as_str()));
                }
            }
        }
        out
    }
}
fn is_model_content(event: &Value) -> bool {
    event.get("type").and_then(Value::as_str) == Some("step")
        && event.get("name").and_then(Value::as_str) == Some("model-content")
}
fn encode_response_output(
    connection: &Connection,
    session: &str,
    event: &mut Value,
) -> Result<Option<String>> {
    if !is_model_content(event) {
        return Ok(None);
    }
    let Some(output) = event
        .get("data")
        .and_then(|data| data.get("response_output"))
    else {
        return Ok(None);
    };
    let body = serde_json::to_string(output).map_err(error)?;
    if body.len() <= RESPONSE_OUTPUT_THRESHOLD {
        return Ok(None);
    }
    let reference = hash("response-output", &body);
    connection
        .prepare_cached(
            "INSERT OR IGNORE INTO timeline_content(session_id,hash,kind,body) VALUES(?1,?2,'response-output',?3)",
        )
        .map_err(error)?
        .execute(params![session, reference, body])
        .map_err(error)?;
    event["data"]
        .as_object_mut()
        .expect("response_output belongs to data")
        .remove("response_output");
    Ok(Some(reference))
}
impl WireEvent {
    fn drafts_mut(&mut self) -> impl Iterator<Item = &mut WireDraft> {
        self.trace.iter_mut().flat_map(|trace| {
            std::iter::once(&mut trace.original).chain(
                trace
                    .steps
                    .iter_mut()
                    .filter_map(|step| step.result.as_mut()),
            )
        })
    }

    pub(super) fn externalize_arrays(
        &mut self,
        connection: &Connection,
        session: &str,
    ) -> Result<bool> {
        let mut changed = false;
        if self.changes.is_none() {
            self.changes = arrays::encode(connection, session, &mut self.event)?;
            changed |= self.changes.is_some();
        }
        for draft in self.drafts_mut() {
            if draft.changes.is_none() {
                draft.changes = arrays::encode(connection, session, &mut draft.event)?;
                changed |= draft.changes.is_some();
            }
        }
        Ok(changed)
    }

    pub(super) fn externalize_response_output(
        &mut self,
        connection: &Connection,
        session: &str,
    ) -> Result<bool> {
        let mut changed = false;
        if self.response_output.is_none() {
            self.response_output = encode_response_output(connection, session, &mut self.event)?;
            changed |= self.response_output.is_some();
        }
        for draft in self.drafts_mut() {
            if draft.response_output.is_none() {
                draft.response_output =
                    encode_response_output(connection, session, &mut draft.event)?;
                changed |= draft.response_output.is_some();
            }
        }
        Ok(changed)
    }

    pub(super) fn array_references(&self) -> impl Iterator<Item = &arrays::Reference> {
        self.parts().filter_map(|(_, _, changes, _)| changes)
    }
    /// The list a stored request row references, `None` for a v16 row.
    pub(super) fn list(&self) -> Result<Option<&ListReferences>> {
        match &self.refs {
            Some(Refs::List(refs)) => Ok(Some(refs)),
            Some(Refs::Messages(_)) => Ok(None),
            None => Err(error("event request references do not match event kind")),
        }
    }
    /// The content rows this event and its before trace reference directly,
    /// paired with each edge's expected `timeline_content.kind`.
    pub(super) fn references(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.parts().flat_map(|(_, refs, _, response_output)| {
            refs.into_iter()
                .flat_map(Refs::hashes)
                .chain(response_output.map(|hash| ("response-output", hash)))
        })
    }

    fn parts(
        &self,
    ) -> impl Iterator<
        Item = (
            &Value,
            Option<&Refs>,
            Option<&arrays::Reference>,
            Option<&str>,
        ),
    > {
        let drafts = self.trace.iter().flat_map(|trace| {
            std::iter::once(&trace.original)
                .chain(trace.steps.iter().filter_map(|step| step.result.as_ref()))
        });
        std::iter::once((
            &self.event,
            self.refs.as_ref(),
            self.changes.as_ref(),
            self.response_output.as_deref(),
        ))
        .chain(drafts.map(|draft| {
            (
                &draft.event,
                draft.refs.as_ref(),
                draft.changes.as_ref(),
                draft.response_output.as_deref(),
            )
        }))
    }
}

pub(super) fn hash(kind: &str, body: &str) -> String {
    format!(
        "{:x}",
        Sha256::new()
            .chain_update(kind)
            .chain_update([0])
            .chain_update(body)
            .finalize()
    )
}
pub(super) fn request(kind: &EventKind) -> Option<&Arc<ModelRequest>> {
    match kind {
        EventKind::ContextPrepare(data) => Some(&data.request),
        EventKind::ModelCall(data) => Some(&data.request),
        _ => None,
    }
}
pub(super) fn request_mut(kind: &mut EventKind) -> Option<&mut Arc<ModelRequest>> {
    match kind {
        EventKind::ContextPrepare(data) => Some(&mut data.request),
        EventKind::ModelCall(data) => Some(&mut data.request),
        _ => None,
    }
}
/// The drafts of a before trace, in the order their references are stored.
pub(super) fn drafts(trace: &Option<TimelineTrace>) -> impl Iterator<Item = &EventDraft> {
    trace.iter().flat_map(|trace| {
        std::iter::once(&trace.original)
            .chain(trace.steps.iter().filter_map(|step| step.result.as_ref()))
    })
}

/// A content row a record adds, written with `INSERT OR IGNORE`.
pub(super) struct ContentRow {
    pub hash: String,
    pub kind: &'static str,
    pub body: String,
}
/// A request a list is encoded against (§6.1 of the request storage
/// design): the previous request in the logical history of a record's
/// branch, or a draft's record request.
#[derive(Clone)]
pub(super) struct Previous {
    pub sequence: u64,
    pub values: Values,
    pub refs: ListReferences,
}
#[derive(Clone)]
pub(super) enum Values {
    /// Known values of the previous prefix, written in this round, held by
    /// the writer memo, or proved from the current request's addresses.
    Written(Arc<ModelRequest>),
    /// Rebuilt from its stored list.
    Stored(Arc<Rebuilt>),
}
impl Values {
    fn messages(&self) -> &[Arc<Message>] {
        match self {
            Values::Written(request) => &request.messages,
            Values::Stored(request) => &request.messages,
        }
    }
    fn tools(&self) -> Option<&Arc<Vec<ToolDefinition>>> {
        match self {
            Values::Written(request) => request.tools.as_ref(),
            Values::Stored(request) => request.tools.as_ref(),
        }
    }
    fn system(&self) -> Option<&Arc<SystemPrompt>> {
        match self {
            Values::Written(request) => request.system.as_ref(),
            Values::Stored(request) => request.system.as_ref(),
        }
    }
    fn capability_snapshot(&self) -> Option<&ModelCapabilitySnapshot> {
        match self {
            Values::Written(request) => request.capability_snapshot.as_ref(),
            Values::Stored(request) => request.capability_snapshot.as_deref(),
        }
    }
}
/// The length of the common prefix of the previous request's messages and
/// `request`'s, by pointer and then by value.
pub(super) fn prefix(previous: &Previous, request: &ModelRequest) -> usize {
    previous
        .values
        .messages()
        .iter()
        .take(previous.refs.length)
        .zip(&request.messages)
        .take_while(|(kept, message)| Arc::ptr_eq(kept, message) || kept == message)
        .count()
}
fn node_body_sqlite(
    parent: Option<&str>,
    message: &Message,
    mut on_output: impl FnMut(String, String),
) -> Result<(String, String)> {
    let mut response_output = None;
    let stripped;
    let stored_message = if let Some(output) = &message.response_output {
        let output_body = serde_json::to_string(output).map_err(error)?;
        if output_body.len() > RESPONSE_OUTPUT_THRESHOLD {
            let output_hash = hash("response-output", &output_body);
            on_output(output_hash.clone(), output_body);
            response_output = Some(output_hash);
            stripped = Message {
                role: message.role,
                content: message.content.clone(),
                response_output: None,
            };
            &stripped
        } else {
            message
        }
    } else {
        message
    };
    let body = serde_json::to_string(&Node {
        parent,
        message: stored_message,
        response_output,
    })
    .map_err(error)?;
    let node_hash = hash("node", &body);
    Ok((node_hash, body))
}
/// Whether `request` proves the complete stored prefix and fixed values
/// by their content addresses. A different address still requires value
/// comparison because serialization order need not define value equality.
pub(super) fn matches_list(request: &ModelRequest, refs: &ListReferences) -> Result<bool> {
    if request.messages.len() < refs.length {
        return Ok(false);
    }
    let mut parent = None::<String>;
    for message in &request.messages[..refs.length] {
        let (node_hash, _) = node_body_sqlite(parent.as_deref(), message, |_, _| {})?;
        parent = Some(node_hash);
    }
    if parent != refs.list {
        return Ok(false);
    }
    let tools = request
        .tools
        .as_ref()
        .map(|tools| serde_json::to_string(tools).map(|body| hash("tools", &body)))
        .transpose()
        .map_err(error)?;
    if tools != refs.tools {
        return Ok(false);
    }
    let system = request
        .system
        .as_ref()
        .map(|system| serde_json::to_string(system).map(|body| hash("system", &body)))
        .transpose()
        .map_err(error)?;
    if system != refs.system {
        return Ok(false);
    }
    let capability_snapshot = request
        .capability_snapshot
        .as_ref()
        .map(|snapshot| {
            serde_json::to_string(snapshot).map(|body| hash("capability-snapshot", &body))
        })
        .transpose()
        .map_err(error)?;
    Ok(capability_snapshot == refs.capability_snapshot)
}
/// `value`'s address: the previous request's when equal, without
/// serializing; otherwise a content row of `kind`.
fn reuse<T: PartialEq + Serialize>(
    value: Option<&T>,
    previous: Option<(&T, &String)>,
    same_ptr: bool,
    kind: &'static str,
    content: &mut Vec<ContentRow>,
) -> Result<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if let Some((kept, address)) = previous
        && (same_ptr || kept == value)
    {
        return Ok(Some(address.clone()));
    }
    let body = serde_json::to_string(value).map_err(error)?;
    let hash = hash(kind, &body);
    content.push(ContentRow {
        hash: hash.clone(),
        kind,
        body,
    });
    Ok(Some(hash))
}
fn encode_list_with(
    request: &Arc<ModelRequest>,
    keep: usize,
    mut parent: Option<String>,
    previous: Option<&Previous>,
    externalize_v60: bool,
    content: &mut Vec<ContentRow>,
    fresh: &mut HashMap<String, Option<String>>,
) -> Result<ListReferences> {
    for message in &request.messages[keep..] {
        let (node_hash, body) = if externalize_v60 {
            node_body_sqlite(parent.as_deref(), message, |hash, body| {
                content.push(ContentRow {
                    hash,
                    kind: "response-output",
                    body,
                });
            })?
        } else {
            let body = serde_json::to_string(&Node {
                parent: parent.as_deref(),
                message: &**message,
                response_output: None,
            })
            .map_err(error)?;
            (hash("node", &body), body)
        };
        fresh.insert(node_hash.clone(), parent);
        content.push(ContentRow {
            hash: node_hash.clone(),
            kind: "node",
            body,
        });
        parent = Some(node_hash);
    }
    let prev_tools =
        previous.and_then(|previous| previous.values.tools().zip(previous.refs.tools.as_ref()));
    let prev_system =
        previous.and_then(|previous| previous.values.system().zip(previous.refs.system.as_ref()));
    let same_request = previous.is_some_and(
        |previous| matches!(&previous.values, Values::Written(kept) if Arc::ptr_eq(kept, request)),
    );
    Ok(ListReferences {
        list: parent,
        length: request.messages.len(),
        tools: reuse(
            request.tools.as_deref(),
            prev_tools.map(|(kept, address)| (kept.as_ref(), address)),
            prev_tools
                .zip(request.tools.as_ref())
                .is_some_and(|((kept, _), value)| Arc::ptr_eq(kept, value)),
            "tools",
            content,
        )?,
        system: reuse(
            request.system.as_deref(),
            prev_system.map(|(kept, address)| (kept.as_ref(), address)),
            prev_system
                .zip(request.system.as_ref())
                .is_some_and(|((kept, _), value)| Arc::ptr_eq(kept, value)),
            "system",
            content,
        )?,
        capability_snapshot: if externalize_v60 {
            reuse(
                request.capability_snapshot.as_ref(),
                previous.and_then(|previous| {
                    previous
                        .values
                        .capability_snapshot()
                        .zip(previous.refs.capability_snapshot.as_ref())
                }),
                same_request,
                "capability-snapshot",
                content,
            )?
        } else {
            None
        },
    })
}
/// Encodes `request` as a list that keeps the first `keep` messages of
/// `previous`, whose node at `keep - 1` is `parent`: a node for each later
/// message, and `tools` and `system` reused when equal. Used by the PostgreSQL
/// backend, whose physical format stays independent of SQLite v60.
pub(super) fn encode_list(
    request: &Arc<ModelRequest>,
    keep: usize,
    parent: Option<String>,
    previous: Option<&Previous>,
    content: &mut Vec<ContentRow>,
    fresh: &mut HashMap<String, Option<String>>,
) -> Result<ListReferences> {
    encode_list_with(request, keep, parent, previous, false, content, fresh)
}
/// SQLite v60 request encoder: externalizes `capability_snapshot` and any
/// `Message.response_output` above `RESPONSE_OUTPUT_THRESHOLD` alongside the
/// message node chain, `tools`, and `system`.
pub(super) fn encode_list_sqlite(
    request: &Arc<ModelRequest>,
    keep: usize,
    parent: Option<String>,
    previous: Option<&Previous>,
    content: &mut Vec<ContentRow>,
    fresh: &mut HashMap<String, Option<String>>,
) -> Result<ListReferences> {
    encode_list_with(request, keep, parent, previous, true, content, fresh)
}
fn bare_with_snapshot(kind: &EventKind, keep_snapshot: bool) -> Option<EventKind> {
    let request = request(kind)?;
    let mut kind = kind.clone();
    *request_mut(&mut kind)? = Arc::new(ModelRequest {
        provider_id: request.provider_id.clone(),
        model_id: request.model_id.clone(),
        capability_snapshot: keep_snapshot
            .then(|| request.capability_snapshot.clone())
            .flatten(),
        messages: vec![],
        tools: request.tools.as_ref().map(|_| Arc::default()),
        system: request
            .system
            .as_ref()
            .map(|_| Arc::new(SystemPrompt::Text(String::new()))),
        config: request.config.clone(),
        metadata: request.metadata.clone(),
    });
    Some(kind)
}
/// A copy of `kind` whose request carries no content, so that the rest of
/// its event serializes without copying messages, `tools` or `system`;
/// `None` for a kind without a request. Used by the PostgreSQL backend.
pub(super) fn bare(kind: &EventKind) -> Option<EventKind> {
    bare_with_snapshot(kind, true)
}
fn bare_sqlite(kind: &EventKind) -> Option<EventKind> {
    bare_with_snapshot(kind, false)
}
/// The stored form of an event or draft, serialized from its `bare_sqlite` copy:
/// its request moves to `refs`.
fn strip(kind: &EventKind, mut event: Value, refs: Option<ListReferences>) -> Result<WireDraft> {
    let refs = match (request(kind), refs) {
        (Some(request), Some(refs)) => {
            if refs.capability_snapshot.is_some() != request.capability_snapshot.is_some() {
                return Err(error(
                    "request capability_snapshot reference does not match request",
                ));
            }
            let data = event["data"]["request"]
                .as_object_mut()
                .ok_or_else(|| error("model request is missing in event encoding"))?;
            data.remove("tools");
            data.remove("system");
            Some(Refs::List(refs))
        }
        (None, None) => None,
        _ => return Err(error("request lists do not match event kinds")),
    };
    Ok(WireDraft {
        event,
        refs,
        changes: None,
        response_output: None,
    })
}
/// The stored form of `record`, with `lists` holding the list of its event
/// request and of each request draft of its trace, in `drafts` order, and
/// `None` for an event or draft without a request.
pub(super) fn encode(
    record: &StoredEvent,
    mut lists: impl Iterator<Item = Option<ListReferences>>,
) -> Result<WireEvent> {
    let mut next = |kind: &EventKind, value: Value| strip(kind, value, lists.next().flatten());
    let source = &record.event;
    let event = match bare_sqlite(&source.kind) {
        Some(kind) => serde_json::to_value(AgentEvent {
            id: source.id.clone(),
            sequence: source.sequence,
            create_at: source.create_at,
            tags: source.tags.clone(),
            parent_call_id: source.parent_call_id.clone(),
            kind,
        }),
        None => serde_json::to_value(source),
    }
    .map_err(error)?;
    let event = next(&source.kind, event)?;
    let mut draft = |draft: &EventDraft| {
        let value = match bare_sqlite(&draft.kind) {
            Some(kind) => serde_json::to_value(EventDraft {
                id: draft.id.clone(),
                tags: draft.tags.clone(),
                parent_call_id: draft.parent_call_id.clone(),
                kind,
            }),
            None => serde_json::to_value(draft),
        }
        .map_err(error)?;
        next(&draft.kind, value)
    };
    let trace = record
        .trace
        .as_ref()
        .map(|trace| {
            Ok::<_, dim_agent_runtime::AgentError>(WireTrace {
                event_id: trace.event_id.clone(),
                original: draft(&trace.original)?,
                steps: trace
                    .steps
                    .iter()
                    .map(|step| {
                        Ok(WireStep {
                            handler: step.handler.clone(),
                            result: step.result.as_ref().map(&mut draft).transpose()?,
                        })
                    })
                    .collect::<Result<_>>()?,
            })
        })
        .transpose()?;
    Ok(WireEvent {
        event: event.event,
        refs: event.refs,
        changes: None,
        response_output: None,
        trace,
        batch_end: record.batch_end,
    })
}

#[derive(Clone)]
enum Content {
    Message(Arc<Message>),
    Node(Arc<Node>),
    Tools(Arc<Vec<ToolDefinition>>),
    System(Arc<SystemPrompt>),
    CapabilitySnapshot(Arc<ModelCapabilitySnapshot>),
    ResponseOutput(Arc<ProviderResponseOutput>),
    Element(Arc<arrays::Element>),
}
/// Bytes of content bodies one read keeps decoded. Each
/// request repeats the content of the one before, so the budget must hold
/// one request's distinct content, or every request evicts what the next
/// one needs; 64 MiB is many times a 1M-token context.
pub(super) const CONTENT_BUDGET: usize = 64 << 20;
/// Decoded request content of one read, by reference. A
/// miss that would take the bodies past the budget first drops every entry,
/// which also drops content no later request references, such as content a
/// compaction replaced; a body larger than the budget is not kept.
struct ContentCache {
    entries: foldhash::HashMap<String, Content>,
    bytes: usize,
    budget: usize,
}
impl ContentCache {
    fn new(budget: usize) -> Self {
        Self {
            entries: Default::default(),
            bytes: 0,
            budget,
        }
    }
    fn get(&self, reference: &str) -> Option<Content> {
        self.entries.get(reference).cloned()
    }
    fn load(&mut self, connection: &Connection, session: &str, reference: &str) -> Result<Content> {
        if let Some(content) = self.entries.get(reference) {
            return Ok(content.clone());
        }
        self.fetch(connection, session, reference)
    }
    /// Loads and checks `reference`'s row and keeps it decoded.
    fn fetch(
        &mut self,
        connection: &Connection,
        session: &str,
        reference: &str,
    ) -> Result<Content> {
        let (kind, body): (String, String) = connection
            .prepare_cached(
                "SELECT kind, body FROM timeline_content WHERE session_id = ?1 AND hash = ?2",
            )
            .map_err(error)?
            .query_row(params![session, reference], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()
            .map_err(error)?
            .ok_or_else(|| error(format!("missing request content {reference}")))?;
        if hash(&kind, &body) != reference {
            return Err(error(format!("request content hash mismatch {reference}")));
        }
        let content = match kind.as_str() {
            "message" => Content::Message(Arc::new(serde_json::from_str(&body).map_err(error)?)),
            "node" => Content::Node(Arc::new(serde_json::from_str(&body).map_err(error)?)),
            "tools" => Content::Tools(Arc::new(serde_json::from_str(&body).map_err(error)?)),
            "system" => Content::System(Arc::new(serde_json::from_str(&body).map_err(error)?)),
            "capability-snapshot" => {
                Content::CapabilitySnapshot(Arc::new(serde_json::from_str(&body).map_err(error)?))
            }
            "response-output" => {
                Content::ResponseOutput(Arc::new(serde_json::from_str(&body).map_err(error)?))
            }
            "array-element" => {
                Content::Element(Arc::new(serde_json::from_str(&body).map_err(error)?))
            }
            _ => return Err(error(format!("unknown request content kind {kind}"))),
        };
        if body.len() <= self.budget {
            if self.bytes + body.len() > self.budget {
                self.entries.clear();
                self.bytes = 0;
            }
            self.bytes += body.len();
            self.entries.insert(reference.into(), content.clone());
        }
        Ok(content)
    }
}

/// Node loads one connection hold makes at most: a list walk then releases
/// the connection and continues in the next hold (§7.2 of the request
/// storage design).
pub(super) const NODE_LOADS_PER_HOLD: usize = 256;
/// Node rows readers loaded from SQLite and how they were spread over
/// connection holds, and the nodes the writer encoded. Feature `testing`
/// only.
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeLoads {
    pub loads: usize,
    /// Holds that loaded at least one node.
    pub holds: usize,
    pub max_per_hold: usize,
    /// Loads made inside a write transaction.
    pub in_transaction: usize,
    /// Nodes the writer serialized and hashed for new lists.
    pub encoded: usize,
}
#[cfg(feature = "testing")]
impl NodeLoads {
    pub(super) fn add(&mut self, other: NodeLoads) {
        self.loads += other.loads;
        self.holds += other.holds;
        self.in_transaction += other.in_transaction;
        self.encoded += other.encoded;
        self.max_per_hold = self.max_per_hold.max(other.max_per_hold);
    }
}
/// A request's messages, tools, system prompt and capability snapshot, rebuilt
/// from its row.
pub(super) struct Rebuilt {
    messages: Vec<Arc<Message>>,
    tools: Option<Arc<Vec<ToolDefinition>>>,
    system: Option<Arc<SystemPrompt>>,
    capability_snapshot: Option<Arc<ModelCapabilitySnapshot>>,
}
/// A list walk that ran out of node loads in its hold: the list, the next
/// node to load and its position, and the messages loaded so far, last
/// first.
struct Walk {
    list: String,
    next: String,
    position: usize,
    loaded: Vec<(String, Arc<Message>)>,
}

struct ArrayWalk {
    id: String,
    values: Vec<Value>,
}
/// Whether a read rebuilds the request bodies it returns: the `request` of
/// `context/prepare` and `model/call` records.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RequestBodies {
    /// Rebuild every request from its references (§7 of the request storage
    /// design).
    Rebuild,
    /// Leave every request as its record holds it: no messages and, where
    /// the record has them, no `tools` or `system`. For readers that discard
    /// these records or use only their other fields (§7.5).
    Unused,
}
/// The decoding state of one read call, carried across
/// its connection holds: what it does with request bodies, the content cache, the
/// last event request rebuilt from a list with its node addresses (§7.1 of
/// the request storage design), and, when a hold ran out of node loads, the
/// record being decoded and its interrupted walk.
pub(super) struct Reader {
    request_bodies: RequestBodies,
    cache: ContentCache,
    kept: Vec<Arc<Message>>,
    kept_nodes: Vec<String>,
    walk: Option<Walk>,
    /// The requests of the record being decoded rebuilt so far.
    rebuilt: Vec<ResolvedDraft>,
    array_walk: Option<ArrayWalk>,
    /// Node loads in the current hold.
    hold: usize,
    #[cfg(feature = "testing")]
    loads: NodeLoads,
}
impl Default for Reader {
    fn default() -> Self {
        Self::new(CONTENT_BUDGET)
    }
}
impl Reader {
    pub(super) fn new(budget: usize) -> Self {
        Self::with_request_bodies(budget, RequestBodies::Rebuild)
    }
    /// A reader that does not rebuild the requests it returns.
    pub(super) fn without_request_bodies(budget: usize) -> Self {
        Self::with_request_bodies(budget, RequestBodies::Unused)
    }
    fn with_request_bodies(budget: usize, request_bodies: RequestBodies) -> Self {
        Self {
            request_bodies,
            cache: ContentCache::new(budget),
            kept: vec![],
            kept_nodes: vec![],
            walk: None,
            rebuilt: vec![],
            array_walk: None,
            hold: 0,
            #[cfg(feature = "testing")]
            loads: NodeLoads::default(),
        }
    }
    /// Starts a connection hold with a full allowance of node loads.
    pub(super) fn begin_hold(&mut self) {
        #[cfg(feature = "testing")]
        if self.hold > 0 {
            self.loads.holds += 1;
            self.loads.max_per_hold = self.loads.max_per_hold.max(self.hold);
        }
        self.hold = 0;
    }
    /// The node loads of this reader's holds so far.
    #[cfg(feature = "testing")]
    pub(super) fn loads(&mut self) -> NodeLoads {
        self.begin_hold();
        self.loads
    }
    /// Node `address`, or `None` when this hold has no node load left.
    fn node(
        &mut self,
        connection: &Connection,
        session: &str,
        address: &str,
    ) -> Result<Option<Arc<Node>>> {
        let Some(content) = self.content(connection, session, address)? else {
            return Ok(None);
        };
        match content {
            Content::Node(node) => Ok(Some(node)),
            _ => Err(error("request list references wrong content kind")),
        }
    }

    fn content(
        &mut self,
        connection: &Connection,
        session: &str,
        address: &str,
    ) -> Result<Option<Content>> {
        let content = match self.cache.get(address) {
            Some(content) => content,
            None if self.hold == NODE_LOADS_PER_HOLD => return Ok(None),
            None => {
                self.hold += 1;
                #[cfg(feature = "testing")]
                {
                    self.loads.loads += 1;
                    self.loads.in_transaction += usize::from(!connection.is_autocommit());
                }
                self.cache.fetch(connection, session, address)?
            }
        };
        Ok(Some(content))
    }

    pub(super) fn element(
        &mut self,
        connection: &Connection,
        session: &str,
        array: &arrays::Reference,
        index: u64,
    ) -> Result<Option<Value>> {
        let reference = arrays::content_ref(connection, session, array, index)?
            .ok_or_else(|| error("array element is outside its source"))?;
        let Some(content) = self.content(connection, session, &reference)? else {
            return Ok(None);
        };
        let Content::Element(element) = content else {
            return Err(error("array references wrong content kind"));
        };
        if element.array != array.id || element.index != index {
            return Err(error("array element identity mismatch"));
        }
        Ok(Some(element.value.clone()))
    }

    fn array(
        &mut self,
        connection: &Connection,
        session: &str,
        array: &arrays::Reference,
    ) -> Result<Option<Value>> {
        arrays::check(connection, session, array)?;
        let mut walk = self.array_walk.take().unwrap_or_else(|| ArrayWalk {
            id: array.id.clone(),
            values: Vec::new(),
        });
        if walk.id != array.id {
            return Err(error("array decoding changed source"));
        }
        while u64::try_from(walk.values.len()).map_err(error)? < array.length {
            let index = u64::try_from(walk.values.len()).map_err(error)?;
            let Some(value) = self.element(connection, session, array, index)? else {
                self.array_walk = Some(walk);
                return Ok(None);
            };
            walk.values.push(value);
        }
        if arrays::fingerprint(&walk.values)?.0 != array.id {
            return Err(error("array content hash mismatch"));
        }
        Ok(Some(Value::Array(walk.values)))
    }
    /// The parent of node `address`, or `None` when this hold has no node
    /// load left; for stepping back through a list.
    pub(super) fn parent(
        &mut self,
        connection: &Connection,
        session: &str,
        address: &str,
    ) -> Result<Option<String>> {
        Ok(match self.node(connection, session, address)? {
            Some(node) => Some(
                node.parent
                    .clone()
                    .ok_or_else(|| error("request list length mismatch"))?,
            ),
            None => None,
        })
    }
    /// The messages of the list ending at `list`, `length` long. The walk
    /// goes from the last node towards the first and stops at the first
    /// node the kept request has at the same position: content addresses
    /// make the rest of the list the kept request's. An event request
    /// becomes the kept request. `None` when this hold ran out of node
    /// loads; the next call with the same list continues the walk.
    fn messages(
        &mut self,
        connection: &Connection,
        session: &str,
        list: Option<&String>,
        length: usize,
        event: bool,
    ) -> Result<Option<Vec<Arc<Message>>>> {
        let Some(last) = list.filter(|_| length > 0) else {
            if list.is_some() || length > 0 {
                return Err(error("request list length mismatch"));
            }
            if event {
                self.kept.clear();
                self.kept_nodes.clear();
            }
            return Ok(Some(vec![]));
        };
        let mut walk = match self.walk.take() {
            Some(walk) if walk.list == *last => walk,
            _ => Walk {
                list: last.clone(),
                next: last.clone(),
                position: length - 1,
                loaded: vec![],
            },
        };
        let shared = loop {
            if self.kept_nodes.get(walk.position) == Some(&walk.next) {
                break walk.position + 1;
            }
            let Some(node) = self.node(connection, session, &walk.next)? else {
                self.walk = Some(walk);
                return Ok(None);
            };
            let message = if let Some(reference) = &node.response_output {
                if node.message.response_output.is_some() {
                    return Err(error(
                        "request node response_output reference also has inline response_output",
                    ));
                }
                let Some(output) = self.response_output(connection, session, reference)? else {
                    self.walk = Some(walk);
                    return Ok(None);
                };
                let mut message = (*node.message).clone();
                message.response_output = Some((*output).clone());
                Arc::new(message)
            } else {
                node.message.clone()
            };
            match (&node.parent, walk.position) {
                (None, 0) => {
                    walk.loaded.push((std::mem::take(&mut walk.next), message));
                    break 0;
                }
                (Some(parent), position) if position > 0 => {
                    let address = std::mem::replace(&mut walk.next, parent.clone());
                    walk.loaded.push((address, message));
                    walk.position -= 1;
                }
                _ => return Err(error("request list length mismatch")),
            }
        };
        let loaded = walk.loaded.into_iter().rev();
        if !event {
            let mut messages = self.kept[..shared].to_vec();
            messages.extend(loaded.map(|(_, message)| message));
            return Ok(Some(messages));
        }
        self.kept.truncate(shared);
        self.kept_nodes.truncate(shared);
        for (address, message) in loaded {
            self.kept_nodes.push(address);
            self.kept.push(message);
        }
        Ok(Some(self.kept.clone()))
    }
    fn tools(
        &mut self,
        connection: &Connection,
        session: &str,
        reference: &str,
    ) -> Result<Arc<Vec<ToolDefinition>>> {
        match self.cache.load(connection, session, reference)? {
            Content::Tools(value) => Ok(value),
            _ => Err(error("request tools reference wrong content kind")),
        }
    }
    fn system(
        &mut self,
        connection: &Connection,
        session: &str,
        reference: &str,
    ) -> Result<Arc<SystemPrompt>> {
        match self.cache.load(connection, session, reference)? {
            Content::System(value) => Ok(value),
            _ => Err(error("request system references wrong content kind")),
        }
    }
    fn capability_snapshot(
        &mut self,
        connection: &Connection,
        session: &str,
        reference: &str,
    ) -> Result<Arc<ModelCapabilitySnapshot>> {
        match self.cache.load(connection, session, reference)? {
            Content::CapabilitySnapshot(value) => Ok(value),
            _ => Err(error(
                "request capability_snapshot references wrong content kind",
            )),
        }
    }
    fn response_output(
        &mut self,
        connection: &Connection,
        session: &str,
        reference: &str,
    ) -> Result<Option<Arc<ProviderResponseOutput>>> {
        let Some(content) = self.content(connection, session, reference)? else {
            return Ok(None);
        };
        match content {
            Content::ResponseOutput(value) => Ok(Some(value)),
            _ => Err(error("response_output references wrong content kind")),
        }
    }
    /// Projects an event property, resolving only the referenced request fields it uses.
    /// `None` resumes the same projection after the next node-load allowance begins.
    pub(super) fn property(
        &mut self,
        connection: &Connection,
        session: &str,
        wire: &WireEvent,
        path: &str,
    ) -> Result<Option<QueryValue>> {
        let mut changes = None;
        if let Some(array) = &wire.changes {
            if wire.event["data"].get("changes").is_some() {
                return Err(error("array reference also has inline changes"));
            }
            if let Some(rest) = path.strip_prefix("data.changes") {
                arrays::check(connection, session, array)?;
                if rest.is_empty() || rest.starts_with("[]") {
                    let Some(value) = self.array(connection, session, array)? else {
                        return Ok(None);
                    };
                    return project_property(&value, rest).map(Some);
                }
                if let Some(index) = rest.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
                    let number = index.0.parse::<u64>().map_err(error)?;
                    if number >= array.length {
                        return Ok(Some(QueryValue::Missing));
                    }
                    let Some(value) = self.element(connection, session, array, number)? else {
                        return Ok(None);
                    };
                    return project_property(&value, index.1.trim_prefix('.')).map(Some);
                }
                if rest.starts_with('.') {
                    return Ok(Some(QueryValue::Missing));
                }
            }
            if path == "data" {
                let Some(value) = self.array(connection, session, array)? else {
                    return Ok(None);
                };
                changes = Some(value);
            }
        }
        let mut response_output = None;
        if let Some(reference) = &wire.response_output {
            if wire.event["data"].get("response_output").is_some() {
                return Err(error(
                    "response_output reference also has inline response_output",
                ));
            }
            if let Some(rest) = path.strip_prefix("data.response_output")
                && (rest.is_empty() || rest.starts_with('.') || rest.starts_with('['))
            {
                let Some(output) = self.response_output(connection, session, reference)? else {
                    return Ok(None);
                };
                return project_property(&*output, rest.trim_prefix('.')).map(Some);
            }
            if path == "data" {
                let Some(output) = self.response_output(connection, session, reference)? else {
                    return Ok(None);
                };
                response_output = Some(serde_json::to_value(&*output).map_err(error)?);
            }
        }
        let Some(refs) = &wire.refs else {
            if changes.is_some() || response_output.is_some() {
                let mut data = wire.event["data"]
                    .as_object()
                    .ok_or_else(|| error("referenced event has no data object"))?
                    .clone();
                if let Some(changes) = changes {
                    data.insert("changes".into(), changes);
                }
                if let Some(response_output) = response_output {
                    data.insert("response_output".into(), response_output);
                }
                return Ok(Some(QueryValue::Value {
                    value: Value::Object(data),
                }));
            }
            return project_property(&wire.event, path).map(Some);
        };
        if let Refs::List(list) = refs
            && list.capability_snapshot.is_some()
            && wire.event["data"]["request"]
                .get("capabilitySnapshot")
                .is_some()
        {
            return Err(error(
                "request capability_snapshot reference also has inline capabilitySnapshot",
            ));
        }
        for field in ["messages", "tools", "system", "capabilitySnapshot"] {
            let prefix = format!("data.request.{field}");
            if let Some(rest) = path.strip_prefix(&prefix)
                && (rest.is_empty() || rest.starts_with('.') || rest.starts_with('['))
            {
                if field == "capabilitySnapshot"
                    && !matches!(refs, Refs::List(list) if list.capability_snapshot.is_some())
                {
                    return project_property(&wire.event, path).map(Some);
                }
                return self.request_property(
                    connection,
                    session,
                    refs,
                    field,
                    rest.trim_prefix('.'),
                );
            }
        }
        if !matches!(path, "data" | "data.request") {
            return project_property(&wire.event, path).map(Some);
        }
        let mut request = wire
            .event
            .get("data")
            .and_then(|data| data.get("request"))
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| error("request references have no request object"))?;
        for field in ["messages", "tools", "system"] {
            let Some(value) = self.request_property(connection, session, refs, field, "")? else {
                return Ok(None);
            };
            match value {
                QueryValue::Missing => {
                    request.remove(field);
                }
                QueryValue::Value { value } => {
                    request.insert(field.into(), value);
                }
                QueryValue::Elements { .. } => {
                    unreachable!("a whole request field is one JSON value")
                }
            }
        }
        if let Refs::List(list) = refs
            && let Some(reference) = &list.capability_snapshot
        {
            let snapshot = self.capability_snapshot(connection, session, reference)?;
            request.insert(
                "capabilitySnapshot".into(),
                serde_json::to_value(&*snapshot).map_err(error)?,
            );
        }
        let value = if path == "data.request" {
            Value::Object(request)
        } else {
            let mut data = wire.event["data"]
                .as_object()
                .expect("the request belongs to data")
                .clone();
            if let Some(changes) = changes {
                data.insert("changes".into(), changes);
            }
            if let Some(response_output) = response_output {
                data.insert("response_output".into(), response_output);
            }
            data.insert("request".into(), Value::Object(request));
            Value::Object(data)
        };
        Ok(Some(QueryValue::Value { value }))
    }

    fn request_property(
        &mut self,
        connection: &Connection,
        session: &str,
        refs: &Refs,
        field: &str,
        path: &str,
    ) -> Result<Option<QueryValue>> {
        if field == "messages" {
            let messages = match refs {
                Refs::List(refs) => {
                    let Some(messages) =
                        self.messages(connection, session, refs.list.as_ref(), refs.length, true)?
                    else {
                        return Ok(None);
                    };
                    messages
                }
                Refs::Messages(refs) => refs
                    .messages
                    .iter()
                    .map(
                        |reference| match self.cache.load(connection, session, reference)? {
                            Content::Message(message) => Ok(message),
                            _ => Err(error("request message references wrong content kind")),
                        },
                    )
                    .collect::<Result<Vec<_>>>()?,
            };
            return project_property(&messages, path).map(Some);
        }
        let (tools, system, capability_snapshot) = match refs {
            Refs::List(refs) => (&refs.tools, &refs.system, &refs.capability_snapshot),
            Refs::Messages(refs) => (&refs.tools, &refs.system, &None),
        };
        let value = match field {
            "tools" => match tools {
                Some(reference) => {
                    project_property(&self.tools(connection, session, reference)?, path)?
                }
                None => QueryValue::Missing,
            },
            "system" => match system {
                Some(reference) => {
                    project_property(&self.system(connection, session, reference)?, path)?
                }
                None => QueryValue::Missing,
            },
            "capabilitySnapshot" => match capability_snapshot {
                Some(reference) => project_property(
                    &*self.capability_snapshot(connection, session, reference)?,
                    path,
                )?,
                None => QueryValue::Missing,
            },
            _ => unreachable!("request content is messages, tools, system or capabilitySnapshot"),
        };
        Ok(Some(value))
    }
    /// Rebuilds the request `refs` reference, or `None` when this hold ran
    /// out of node loads. A v16 row resolves each reference through the
    /// cache, and leaves no kept request.
    fn rebuild(
        &mut self,
        connection: &Connection,
        session: &str,
        refs: &Refs,
        event: bool,
    ) -> Result<Option<Rebuilt>> {
        let (messages, tools, system, capability_snapshot) = match refs {
            Refs::Messages(refs) => {
                if event {
                    self.kept.clear();
                    self.kept_nodes.clear();
                }
                let messages = refs
                    .messages
                    .iter()
                    .map(
                        |reference| match self.cache.load(connection, session, reference)? {
                            Content::Message(value) => Ok(value),
                            _ => Err(error("request message references wrong content kind")),
                        },
                    )
                    .collect::<Result<_>>()?;
                (messages, &refs.tools, &refs.system, &None)
            }
            Refs::List(refs) => {
                match self.messages(connection, session, refs.list.as_ref(), refs.length, event)? {
                    Some(messages) => (
                        messages,
                        &refs.tools,
                        &refs.system,
                        &refs.capability_snapshot,
                    ),
                    None => return Ok(None),
                }
            }
        };
        Ok(Some(Rebuilt {
            messages,
            tools: tools
                .as_ref()
                .map(|reference| self.tools(connection, session, reference))
                .transpose()?,
            system: system
                .as_ref()
                .map(|reference| self.system(connection, session, reference))
                .transpose()?,
            capability_snapshot: capability_snapshot
                .as_ref()
                .map(|reference| self.capability_snapshot(connection, session, reference))
                .transpose()?,
        }))
    }
    /// Rebuilds the request a stored request row references, as the writer
    /// encodes against it; `Ok(None)` when this hold ran out of node loads.
    pub(super) fn previous(
        &mut self,
        connection: &Connection,
        session: &str,
        sequence: u64,
        refs: &ListReferences,
    ) -> Result<Option<Previous>> {
        let Some(messages) =
            self.messages(connection, session, refs.list.as_ref(), refs.length, true)?
        else {
            return Ok(None);
        };
        Ok(Some(Previous {
            sequence,
            values: Values::Stored(Arc::new(Rebuilt {
                messages,
                tools: refs
                    .tools
                    .as_ref()
                    .map(|reference| self.tools(connection, session, reference))
                    .transpose()?,
                system: refs
                    .system
                    .as_ref()
                    .map(|reference| self.system(connection, session, reference))
                    .transpose()?,
                capability_snapshot: refs
                    .capability_snapshot
                    .as_ref()
                    .map(|reference| self.capability_snapshot(connection, session, reference))
                    .transpose()?,
            })),
            refs: refs.clone(),
        }))
    }
    /// Decodes `wire`, or hands it back when a list walk ran out of this
    /// hold's node loads: the next call with the same record continues
    /// where it stopped. The event request is rebuilt first and becomes
    /// the kept request; each draft is rebuilt against it. A reader that
    /// does not rebuild requests loads no content and leaves each request
    /// as its record holds it.
    pub(super) fn decode(
        &mut self,
        connection: &Connection,
        session: &str,
        wire: WireEvent,
    ) -> Result<std::result::Result<StoredEvent, WireEvent>> {
        loop {
            let index = self.rebuilt.len();
            let Some((event, refs, array, response_output)) = wire.parts().nth(index) else {
                break;
            };
            let request = match refs {
                Some(_) if self.request_bodies == RequestBodies::Unused => Request::Unused,
                Some(refs) => {
                    if let Refs::List(list) = refs
                        && list.capability_snapshot.is_some()
                        && event["data"]["request"].get("capabilitySnapshot").is_some()
                    {
                        return Err(error(
                            "request capability_snapshot reference also has inline capabilitySnapshot",
                        ));
                    }
                    match self.rebuild(connection, session, refs, index == 0)? {
                        Some(rebuilt) => Request::Rebuilt(rebuilt),
                        None => return Ok(Err(wire)),
                    }
                }
                None => Request::None,
            };
            let changes = if let Some(array) = array {
                if event["data"].get("changes").is_some() {
                    return Err(error("array reference also has inline changes"));
                }
                let Some(value) = self.array(connection, session, array)? else {
                    return Ok(Err(wire));
                };
                Some(value)
            } else {
                None
            };
            let response_output = if let Some(reference) = response_output {
                if event["data"].get("response_output").is_some() {
                    return Err(error(
                        "response_output reference also has inline response_output",
                    ));
                }
                let Some(output) = self.response_output(connection, session, reference)? else {
                    return Ok(Err(wire));
                };
                Some(output)
            } else {
                None
            };
            self.rebuilt.push(ResolvedDraft {
                request,
                changes,
                response_output,
            });
        }
        let rebuilt = std::mem::take(&mut self.rebuilt);
        Ok(Ok(finish(wire, rebuilt.into_iter())?))
    }
}
/// What a read made of one stored request.
enum Request {
    /// Rebuilt from its references.
    Rebuilt(Rebuilt),
    /// Present in the record, not rebuilt because the read does not use
    /// request bodies.
    Unused,
    /// The record or draft is not a request.
    None,
}

struct ResolvedDraft {
    request: Request,
    changes: Option<Value>,
    response_output: Option<Arc<ProviderResponseOutput>>,
}
/// The record of `wire` with each request settled in order: the event's,
/// then each draft's of its trace.
fn finish(
    mut wire: WireEvent,
    mut rebuilt: impl Iterator<Item = ResolvedDraft>,
) -> Result<StoredEvent> {
    let resolved = rebuilt.next().expect("one resolved value per wire part");
    if let Some(changes) = resolved.changes {
        wire.event
            .get_mut("data")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| error("array has no data object"))?
            .insert("changes".into(), changes);
    }
    let mut event: AgentEvent = serde_json::from_value(wire.event).map_err(error)?;
    settle(
        &mut event.kind,
        Some(resolved.request),
        resolved.response_output,
    )?;
    let mut draft = |mut wire: WireDraft| {
        let resolved = rebuilt.next().expect("one resolved value per wire part");
        if let Some(changes) = resolved.changes {
            wire.event
                .get_mut("data")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| error("array has no data object"))?
                .insert("changes".into(), changes);
        }
        let mut draft: EventDraft = serde_json::from_value(wire.event).map_err(error)?;
        settle(
            &mut draft.kind,
            Some(resolved.request),
            resolved.response_output,
        )?;
        Ok::<_, dim_agent_runtime::AgentError>(draft)
    };
    let trace = wire
        .trace
        .map(|trace| {
            Ok::<_, dim_agent_runtime::AgentError>(TimelineTrace {
                event_id: trace.event_id,
                original: draft(trace.original)?,
                steps: trace
                    .steps
                    .into_iter()
                    .map(|step| {
                        Ok(TraceStep {
                            handler: step.handler,
                            result: step.result.map(&mut draft).transpose()?,
                        })
                    })
                    .collect::<Result<_>>()?,
            })
        })
        .transpose()?;
    Ok(StoredEvent {
        event: Arc::new(event),
        trace,
        batch_end: wire.batch_end,
    })
}
fn settle(
    kind: &mut EventKind,
    request: Option<Request>,
    response_output: Option<Arc<ProviderResponseOutput>>,
) -> Result<()> {
    match (request_mut(kind), request) {
        (Some(target), Some(Request::Rebuilt(rebuilt))) => {
            let target = Arc::make_mut(target);
            target.messages = rebuilt.messages;
            target.tools = rebuilt.tools;
            target.system = rebuilt.system;
            if let Some(capability_snapshot) = rebuilt.capability_snapshot {
                target.capability_snapshot = Some((*capability_snapshot).clone());
            }
            Ok(())
        }
        (Some(_), Some(Request::Unused)) | (None, Some(Request::None)) => Ok(()),
        _ => Err(error("event request references do not match event kind")),
    }?;
    if let Some(output) = response_output {
        match kind {
            EventKind::ModelContent(data) => {
                data.response_output = Some((*output).clone());
            }
            _ => {
                return Err(error(
                    "event response_output reference does not match event kind",
                ));
            }
        }
    }
    Ok(())
}
