use agent_client_protocol::v1::schema as acp;
use dim_agent_types::{
    CompactionTrigger, ContentBlock, ContextCompactionResult, ExecStatus, ImageSource,
    McpToolIdentity, ROOT_BRANCH_ID, ToolContent, ToolContentBlock, ToolResult, UserInput,
    grant::{GrantKind, GrantMode, SessionGrant},
    markup, temporary_mcp_server,
};
use dim_client::wire::{Event, EventContent, Progress};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

const TITLE_MAX_CHARS: usize = 80;

const CREATED_DIFF: &str = "--- /dev/null\n";

#[derive(Default)]
struct TextCursor {
    committed: u64,
    emitted: u64,
}

impl TextCursor {
    fn committed(&mut self, text: &str) -> String {
        let start = self.committed;
        self.committed += text.chars().count() as u64;
        self.append(start, text)
    }

    fn append(&mut self, start: u64, text: &str) -> String {
        let end = start + text.chars().count() as u64;
        if end <= self.emitted {
            return String::new();
        }
        let suffix: String = text.chars().skip((self.emitted - start) as usize).collect();
        self.emitted = end;
        suffix
    }
}

pub(crate) struct StreamedText {
    request: String,
    cursor: TextCursor,
}

struct TextPreview {
    turn: Option<String>,
    request: String,
    start: u64,
    text: String,
    after_sequence: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Projection {
    tracked_request: Option<String>,
    preview: Option<TextPreview>,
    pub(crate) through: u64,
    pub(crate) branch: String,
    pub(crate) cwd: PathBuf,
    compaction_updates: bool,
    pub(crate) turn: Option<String>,
    pub(crate) silent_inputs: HashSet<String>,
    pub(crate) inputs: HashMap<String, UserInput>,
    texts: HashMap<String, TextCursor>,
    thoughts: HashMap<String, TextCursor>,
    calls: HashMap<String, Call>,
    compactions: HashMap<u64, CompactionTrigger>,
    closed_requests: HashSet<String>,
}

pub(crate) fn tool_id(branch: &str, request: &str, call: &str) -> String {
    json!([branch, request, call]).to_string()
}

pub(crate) fn compaction_id(branch: &str, start: u64) -> String {
    if branch == ROOT_BRANCH_ID {
        json!(["compaction", start]).to_string()
    } else {
        json!(["compaction", branch, start]).to_string()
    }
}

pub(crate) fn notice_id(kind: &str, operation: &str) -> String {
    json!(["gateway", kind, operation]).to_string()
}

fn meta(lody: Option<Value>, turn: Option<&str>) -> Option<acp::Meta> {
    let mut lody = match (lody, turn) {
        (Some(Value::Object(lody)), _) => lody,
        (Some(_), _) => unreachable!("every lody extension is an object"),
        (None, None) => return None,
        (None, Some(_)) => serde_json::Map::new(),
    };
    if let Some(turn) = turn {
        lody.insert("turnId".into(), json!(turn));
    }
    Some(crate::protocol::lody(Value::Object(lody)))
}

pub(crate) fn compaction_meta(strategy: &str, missing: &[String]) -> Option<(&'static str, Value)> {
    if strategy == "fallback" {
        Some(("fallback", true.into()))
    } else {
        (!missing.is_empty()).then(|| ("missingSections", json!(missing)))
    }
}

fn compaction_fields(strategy: &str, missing: &[String]) -> ToolFields {
    let fields = ToolFields::default();
    if strategy == "fallback" {
        fields.content(vec![text_content(
            "Context compacted without a new model summary",
        )])
    } else if missing.is_empty() {
        fields
    } else {
        fields.content(vec![text_content(&format!(
            "Missing sections: {}",
            missing.join(", ")
        ))])
    }
}

fn text_content(text: &str) -> acp::ToolCallContent {
    acp::ToolCallContent::from(acp::ContentBlock::Text(acp::TextContent::new(text)))
}

fn image(source: &ImageSource) -> Option<acp::ContentBlock> {
    let image = match (&source.file_id, &source.data) {
        (Some(file_id), _) => {
            let mut meta = acp::Meta::new();
            meta.insert("fileId".into(), json!(file_id));
            acp::ImageContent::new("", &source.media_type).meta(meta)
        }
        (None, Some(data)) => acp::ImageContent::new(data, &source.media_type),
        (None, None) => return None,
    };
    Some(acp::ContentBlock::Image(image))
}

#[derive(Default)]
struct Messages {
    turn: Option<String>,
    updates: Vec<acp::SessionUpdate>,
}

impl Messages {
    fn new(turn: Option<String>) -> Self {
        Self {
            turn,
            updates: Vec::new(),
        }
    }

    fn push(&mut self, update: acp::SessionUpdate) {
        self.updates.push(update);
    }

    fn meta(&self, lody: Option<Value>) -> Option<acp::Meta> {
        meta(lody, self.turn.as_deref())
    }

    fn chunk(
        &mut self,
        kind: fn(acp::ContentChunk) -> acp::SessionUpdate,
        message: &str,
        text: String,
    ) {
        if !text.is_empty() {
            let meta = self.meta(None);
            let block = acp::ContentBlock::Text(acp::TextContent::new(text));
            self.push(kind(
                acp::ContentChunk::new(block).message_id(message).meta(meta),
            ));
        }
    }

    fn image(
        &mut self,
        kind: fn(acp::ContentChunk) -> acp::SessionUpdate,
        message: &str,
        source: &ImageSource,
    ) {
        if let Some(block) = image(source) {
            let meta = self.meta(None);
            self.push(kind(
                acp::ContentChunk::new(block).message_id(message).meta(meta),
            ));
        }
    }
}

const SKILL_BLOCK: &str = "<dim-skill name=\"";

fn with_tokens(text: &str) -> String {
    let tokens: Vec<_> = dim_agent_types::skill_token::tokens(text).collect();
    if tokens.is_empty() {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut at = 0;
    for token in tokens {
        out.push_str(&text[at..token.start]);
        out.push('`');
        out.push_str(&text[token.start..token.end]);
        out.push('`');
        at = token.end;
    }
    out.push_str(&text[at..]);
    out
}

fn loaded_skill(index: usize, text: &str) -> Option<String> {
    if markup::runtime_element(index, text) != Some("dim-skill") {
        return None;
    }
    let rest = text.strip_prefix(SKILL_BLOCK)?;
    let name = rest.split('"').next()?;
    (!name.is_empty()).then(|| {
        name.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    })
}

fn tool_content(content: &ToolContent) -> Vec<acp::ToolCallContent> {
    match content {
        ToolContent::Text(_) => vec![text_content(&preview(content))],
        ToolContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                ToolContentBlock::Text { text } => {
                    Some(text_content(&preview(&ToolContent::Text(text.clone()))))
                }
                ToolContentBlock::Image { source } => image(source).map(acp::ToolCallContent::from),
            })
            .collect(),
    }
}

pub(crate) fn preview(content: &ToolContent) -> String {
    let text = match content {
        ToolContent::Text(text) => text.clone(),
        ToolContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(ToolContentBlock::text)
            .collect::<Vec<_>>()
            .join("\n"),
    };
    let mut result = String::new();
    for ch in text.chars() {
        if result.len() + ch.len_utf8() > 16 * 1024 {
            result.push_str("\n[truncated]");
            break;
        }
        result.push(ch);
    }
    result
}

pub(crate) fn notification(session: &str, update: acp::SessionUpdate) -> Value {
    let call = matches!(update, acp::SessionUpdate::ToolCall(_));
    let mut params =
        serde_json::to_value(acp::SessionNotification::new(session.to_owned(), update))
            .expect("an ACP session notification is JSON");
    if call {
        let update = &mut params["update"];
        if update.get("kind").is_none() {
            update["kind"] = json!(acp::ToolKind::Other);
        }
        if update.get("status").is_none() {
            update["status"] = json!(acp::ToolCallStatus::Pending);
        }
    }
    params
}

#[derive(Default)]
struct ToolFields {
    placeholder: bool,
    content: Option<Vec<acp::ToolCallContent>>,
    raw_output: Option<Value>,
    lody: Option<Value>,
}

impl ToolFields {
    fn content(mut self, content: Vec<acp::ToolCallContent>) -> Self {
        self.content = Some(content);
        self
    }

    fn raw_output(mut self, raw_output: Value) -> Self {
        self.raw_output = Some(raw_output);
        self
    }

    fn lody(mut self, lody: Value) -> Self {
        self.lody = Some(lody);
        self
    }
}

pub(crate) fn argument<'a>(input: &'a Value, field: &str) -> Option<&'a str> {
    input
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn content(input: &Value) -> Option<&str> {
    input
        .get("content")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn number(input: &Value, field: &str) -> Option<u64> {
    input.get(field).and_then(Value::as_u64)
}

fn absolute(cwd: &Path, path: &str) -> Option<PathBuf> {
    if path.starts_with('~') {
        return None;
    }
    let path = Path::new(path);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    })
}

fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title: String = joined.chars().take(TITLE_MAX_CHARS).collect();
    if title.chars().count() < joined.chars().count() {
        title.push_str("...");
    }
    title
}

pub(crate) struct Presentation {
    pub(crate) title: String,
    pub(crate) kind: acp::ToolKind,
    pub(crate) locations: Vec<acp::ToolCallLocation>,
}

struct ToolIdentity<'a> {
    name: &'a str,
    mcp: Option<&'a McpToolIdentity>,
}

impl<'a> ToolIdentity<'a> {
    fn new(name: &'a str, mcp: Option<&'a McpToolIdentity>) -> Self {
        Self { name, mcp }
    }
}

pub(crate) fn presentation(
    cwd: &Path,
    name: &str,
    input: &Value,
    mcp: Option<&McpToolIdentity>,
) -> Presentation {
    let path = argument(input, "path");
    let file = |line: Option<u32>| {
        path.and_then(|path| absolute(cwd, path))
            .map(|path| vec![acp::ToolCallLocation::new(path).line(line)])
            .unwrap_or_default()
    };
    let named = |verb: &str| match path {
        Some(path) => format!("{verb} {path}"),
        None => name.to_owned(),
    };
    let (title, kind, locations) = match name {
        "read" => {
            let offset = number(input, "offset");
            let limit = number(input, "limit");
            let mut title = named("Read");
            if path.is_some() && (offset.is_some() || limit.is_some()) {
                let start = offset.unwrap_or(1);
                title.push_str(&format!(":{start}"));
                if let Some(limit) = limit
                    && let Some(end) = start.checked_add(limit.saturating_sub(1))
                {
                    title.push_str(&format!("-{end}"));
                }
            }
            (
                title,
                acp::ToolKind::Read,
                file(offset.and_then(|offset| u32::try_from(offset).ok())),
            )
        }
        "write" => (named("Write"), acp::ToolKind::Edit, file(None)),
        "edit" => (named("Edit"), acp::ToolKind::Edit, file(None)),
        "glob" | "grep" => (
            match argument(input, "pattern") {
                Some(pattern) => match path {
                    Some(path) => format!("Search {pattern} in {path}"),
                    None => format!("Search {pattern}"),
                },
                None => name.to_owned(),
            },
            acp::ToolKind::Search,
            file(None),
        ),
        "web_search" => (
            match argument(input, "query") {
                Some(query) => format!("Search {query}"),
                None => name.to_owned(),
            },
            acp::ToolKind::Search,
            Vec::new(),
        ),
        "web_fetch" => (
            argument(input, "url").unwrap_or(name).to_owned(),
            acp::ToolKind::Fetch,
            Vec::new(),
        ),
        "exec" | "execute" => (
            argument(input, "title")
                .or_else(|| argument(input, "command"))
                .map(one_line)
                .unwrap_or_else(|| name.to_owned()),
            acp::ToolKind::Execute,
            Vec::new(),
        ),
        "agent" => {
            let action = argument(input, "action").unwrap_or("");
            let title = argument(input, "title")
                .or_else(|| argument(input, "taskTitle"))
                .unwrap_or(action);
            let title = match argument(input, "agentId") {
                Some(agent) => format!("{title} · {agent}"),
                None => title.to_owned(),
            };
            (
                if title.is_empty() {
                    name.to_owned()
                } else {
                    one_line(&title)
                },
                acp::ToolKind::Other,
                Vec::new(),
            )
        }
        "skill" => (
            argument(input, "skill_name")
                .map(|skill| one_line(&format!("Skill: {skill}")))
                .unwrap_or_else(|| "Skill".to_owned()),
            acp::ToolKind::Other,
            Vec::new(),
        ),
        "run_js" => (
            argument(input, "title")
                .map(one_line)
                .unwrap_or_else(|| "Run code".to_owned()),
            acp::ToolKind::Execute,
            Vec::new(),
        ),
        "wait" => (
            match argument(input, "taskId") {
                Some(task) => format!("Wait for task {task}"),
                None => "Wait".to_owned(),
            },
            acp::ToolKind::Other,
            Vec::new(),
        ),
        "exec_stop" => (
            match argument(input, "taskId") {
                Some(task) => format!("Stop task {task}"),
                None => "Stop task".to_owned(),
            },
            acp::ToolKind::Other,
            Vec::new(),
        ),
        "schedule" => {
            let action = argument(input, "action").unwrap_or("");
            let job = argument(input, "job_id").or_else(|| {
                input
                    .get("job")
                    .and_then(|job| job.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
            });
            let title = match (action, job) {
                ("create", Some(name)) => format!("Create schedule {name}"),
                ("update", Some(id)) => format!("Update schedule {id}"),
                ("delete", Some(id)) => format!("Delete schedule {id}"),
                ("set_enabled", Some(id)) => match input.get("enabled").and_then(Value::as_bool) {
                    Some(true) => format!("Enable schedule {id}"),
                    Some(false) => format!("Disable schedule {id}"),
                    None => format!("Set schedule {id}"),
                },
                ("run_now", Some(id)) => format!("Run schedule {id}"),
                ("get", Some(id)) => format!("Read schedule {id}"),
                ("history", Some(id)) => format!("Read schedule history {id}"),
                ("list", _) => "List schedules".to_owned(),
                ("create", None) => "Create schedule".to_owned(),
                (_, Some(id)) => format!("{action} schedule {id}"),
                _ => "Schedule".to_owned(),
            };
            (one_line(&title), acp::ToolKind::Other, Vec::new())
        }
        "goal_update" => (
            match argument(input, "status") {
                Some(status) => format!("Update goal to {status}"),
                None => "Update goal".to_owned(),
            },
            acp::ToolKind::Other,
            Vec::new(),
        ),
        "recall" => (
            one_line(
                &argument(input, "about")
                    .map(|about| format!("Recall {about}"))
                    .or_else(|| argument(input, "open").map(|open| format!("Open {open}")))
                    .unwrap_or_else(|| "Recall conversation".to_owned()),
            ),
            acp::ToolKind::Other,
            Vec::new(),
        ),
        _ => (
            mcp.map(|identity| {
                let server = temporary_mcp_server(&identity.server_id)
                    .map(|(_, name)| name)
                    .unwrap_or(&identity.server_id);
                one_line(&format!("{server}/{}", identity.tool_name))
            })
            .unwrap_or_else(|| name.to_owned()),
            acp::ToolKind::Other,
            Vec::new(),
        ),
    };
    Presentation {
        title,
        kind,
        locations,
    }
}

fn grant_kind(kind: GrantKind) -> &'static str {
    match kind {
        GrantKind::File => "file",
        GrantKind::Dir => "dir",
    }
}

fn grant_mode(mode: GrantMode) -> &'static str {
    match mode {
        GrantMode::Read => "read",
        GrantMode::Write => "write",
    }
}

pub(crate) fn approval_presentation(
    cwd: &Path,
    name: &str,
    input: &Value,
    reason: &str,
    mcp: Option<&McpToolIdentity>,
    grant: Option<&SessionGrant>,
) -> Presentation {
    if name == "request_resource_access" {
        let (mode, kind, path): (String, String, String) = match grant {
            Some(grant) => (
                grant_mode(grant.mode).to_owned(),
                grant_kind(grant.kind).to_owned(),
                grant.path.to_string_lossy().into_owned(),
            ),
            None => (
                argument(input, "mode").unwrap_or_default().to_owned(),
                argument(input, "kind").unwrap_or_default().to_owned(),
                argument(input, "path").unwrap_or_default().to_owned(),
            ),
        };
        let mut title = format!("{mode} {kind} {path}: {reason}");
        if let Some(requested) = argument(input, "path")
            && requested != path
        {
            title.push_str(&format!(" (requested {requested})"));
        }
        return Presentation {
            title,
            kind: acp::ToolKind::Other,
            locations: Vec::new(),
        };
    }
    let mut presentation = presentation(cwd, name, input, mcp);
    if matches!(name, "exec" | "execute")
        && argument(input, "title").is_none()
        && !reason.trim().is_empty()
    {
        presentation.title = reason.to_owned();
    }
    if matches!(name, "read" | "write" | "edit")
        && let Some(grant) = grant
    {
        if let Some(requested) = argument(input, "path")
            && grant.path.to_string_lossy().as_ref() != requested
        {
            presentation
                .title
                .push_str(&format!(" (resolves to {})", grant.path.display()));
        }
        if presentation.locations.is_empty() {
            presentation
                .locations
                .push(acp::ToolCallLocation::new(grant.path.clone()));
        } else {
            for location in &mut presentation.locations {
                location.path = grant.path.clone();
            }
        }
    }
    presentation
}

struct Call {
    placeholder: bool,
    mcp: Option<McpToolIdentity>,
    name: String,
    input: Value,
}

fn file_changes(cwd: &Path, call: &Call, result: &ToolResult) -> Vec<acp::ToolCallContent> {
    let Some(path) = argument(&call.input, "path").and_then(|path| absolute(cwd, path)) else {
        return Vec::new();
    };
    match call.name.as_str() {
        "write" if created(result) => content(&call.input)
            .map(|content| vec![acp::ToolCallContent::Diff(acp::Diff::new(path, content))])
            .unwrap_or_default(),
        "edit" => replacements(&call.input)
            .into_iter()
            .map(|(old, new)| {
                acp::ToolCallContent::Diff(acp::Diff::new(path.clone(), new).old_text(old))
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn created(result: &ToolResult) -> bool {
    result
        .structured_content
        .as_ref()
        .and_then(|content| content.get("diff"))
        .and_then(Value::as_str)
        .is_some_and(|diff| diff.starts_with(CREATED_DIFF))
}

fn replacements(input: &Value) -> Vec<(&str, &str)> {
    fn pair(value: &Value) -> Option<(&str, &str)> {
        Some((
            value.get("oldText")?.as_str()?,
            value.get("newText")?.as_str()?,
        ))
    }
    match input.get("edits").and_then(Value::as_array) {
        Some(edits) => edits.iter().filter_map(pair).collect(),
        None => pair(input).into_iter().collect(),
    }
}

impl Projection {
    pub(crate) fn new(
        branch: impl Into<String>,
        cwd: impl Into<PathBuf>,
        compaction_updates: bool,
    ) -> Self {
        Self {
            branch: branch.into(),
            cwd: cwd.into(),
            compaction_updates,
            ..Self::default()
        }
    }

    pub(crate) fn enter_branch(&mut self, branch: impl Into<String>) {
        self.discard_preview();
        self.tracked_request = None;
        self.branch = branch.into();
        self.turn = None;
        self.compactions.clear();
    }

    pub(crate) fn restart_output(
        &mut self,
        events: &[Event],
        turn: Option<&dim_client::wire::TurnBoundary>,
    ) {
        self.discard_preview();
        self.tracked_request = None;
        self.texts.clear();
        self.thoughts.clear();
        self.turn = turn
            .filter(|turn| {
                events
                    .first()
                    .is_some_and(|event| event.sequence > turn.sequence)
            })
            .map(|turn| turn.turn_id.clone());
    }

    pub(crate) fn active_output(&mut self, output: &dim_agent_types::ActiveOutput) {
        self.tracked_request = Some(output.request_id.clone());
        for (cursors, count) in [
            (&mut self.texts, output.text_characters),
            (&mut self.thoughts, output.thinking_characters),
        ] {
            let cursor = cursors.entry(output.request_id.clone()).or_default();
            cursor.committed = count;
            cursor.emitted = cursor.emitted.max(count);
        }
    }

    pub(crate) fn pending_input(&mut self, input: dim_agent_types::PendingInput) {
        if !input.applied
            && let Some(user) = input.user
        {
            self.inputs.insert(input.input_id, user);
        }
    }

    pub(crate) fn remember_input(&mut self, id: String, user: Option<UserInput>) {
        if let Some(user) = user {
            self.inputs.insert(id, user);
        } else {
            self.silent_inputs.insert(id);
        }
    }

    pub(crate) fn track_input(&mut self, event: &Event) -> Option<UserInput> {
        match &event.content {
            EventContent::Input(data) => self.remember_input(event.id.clone(), data.user.clone()),
            EventContent::InputConsumed(data) => {
                let user = self.inputs.remove(&data.input_id);
                if !self.silent_inputs.remove(&data.input_id) {
                    return user;
                }
            }
            EventContent::InputDeleted(data) => {
                self.inputs.remove(&data.input_id);
                self.silent_inputs.remove(&data.input_id);
            }
            _ => {}
        }
        None
    }

    pub(crate) fn pending_exec(
        &mut self,
        task: &dim_agent_types::PendingExec,
    ) -> acp::SessionUpdate {
        let id = json!(["background", task.task_id]).to_string();
        let mut messages = Messages::default();
        self.tool(
            id,
            ToolIdentity::new(&task.description, None),
            Value::Null,
            acp::ToolCallStatus::InProgress,
            ToolFields::default().lody(json!({"task":{"version":1,"taskId":task.task_id,"kind":"background","status":"in_progress","description":task.description,"parentToolCallId":tool_id(&self.branch, &task.request_id, &task.call_id),"startedAtEpochSeconds":task.started_at as f64 / 1000.}})),
            &mut messages,
        );
        messages.updates.pop().expect("task update")
    }

    pub(crate) fn tool_header(&self, id: &acp::ToolCallId) -> Option<(acp::ToolCall, bool)> {
        let call = self.calls.get(&*id.0)?;
        let view = presentation(&self.cwd, &call.name, &call.input, call.mcp.as_ref());
        Some((
            acp::ToolCall::new(id.clone(), view.title)
                .name(call.name.clone())
                .kind(view.kind)
                .locations(view.locations)
                .raw_input(call.input.clone()),
            call.placeholder,
        ))
    }

    fn tool(
        &mut self,
        id: String,
        tool: ToolIdentity<'_>,
        input: Value,
        status: acp::ToolCallStatus,
        fields: ToolFields,
        messages: &mut Messages,
    ) {
        let presentation = presentation(&self.cwd, tool.name, &input, tool.mcp);
        let meta = messages.meta(fields.lody);
        let announced = self
            .calls
            .insert(
                id.clone(),
                Call {
                    placeholder: fields.placeholder,
                    mcp: tool.mcp.cloned(),
                    name: tool.name.to_owned(),
                    input: input.clone(),
                },
            )
            .is_some();
        if !announced {
            messages.push(acp::SessionUpdate::ToolCall(
                acp::ToolCall::new(id, presentation.title)
                    .name(tool.name)
                    .kind(presentation.kind)
                    .status(status)
                    .content(fields.content.unwrap_or_default())
                    .locations(presentation.locations)
                    .raw_input(input)
                    .raw_output(fields.raw_output)
                    .meta(meta),
            ));
            return;
        }
        let mut update = acp::ToolCallUpdateFields::new()
            .status(status)
            .raw_input(input.clone())
            .content(fields.content)
            .raw_output(fields.raw_output);
        if !input.is_null() {
            update = update.title(presentation.title).kind(presentation.kind);
            if !presentation.locations.is_empty() {
                update = update.locations(presentation.locations);
            }
        }
        messages.push(acp::SessionUpdate::ToolCallUpdate(
            acp::ToolCallUpdate::new(id, update).meta(meta),
        ));
    }

    fn compaction(
        &mut self,
        start: u64,
        status: acp::CompactionStatus,
        error: Option<String>,
        details: Option<(&str, Value)>,
        messages: &mut Messages,
    ) {
        let meta = messages.meta(details.map(|(key, value)| json!({(key):value})));
        let mut update =
            acp::CompactionUpdate::new(compaction_id(&self.branch, start), status).meta(meta);
        if let Some(error) = error {
            update = update.error(error);
        }
        messages.push(acp::SessionUpdate::CompactionUpdate(update));
    }

    fn tool_update(
        id: String,
        status: acp::ToolCallStatus,
        fields: ToolFields,
        messages: &mut Messages,
    ) {
        let meta = messages.meta(fields.lody);
        messages.push(acp::SessionUpdate::ToolCallUpdate(
            acp::ToolCallUpdate::new(
                id,
                acp::ToolCallUpdateFields::new()
                    .status(status)
                    .content(fields.content)
                    .raw_output(fields.raw_output),
            )
            .meta(meta),
        ));
    }

    fn result_content(&self, id: &str, result: &ToolResult) -> Vec<acp::ToolCallContent> {
        let mut content: Vec<acp::ToolCallContent> = self
            .calls
            .get(id)
            .filter(|_| result.is_error != Some(true))
            .map(|call| file_changes(&self.cwd, call, result))
            .unwrap_or_default();
        content.extend(tool_content(&result.content));
        content
    }

    pub(crate) fn history_event(&mut self, event: &Event) -> Vec<acp::SessionUpdate> {
        let updates = self.event(event);
        if let EventContent::ToolResult(data) = &event.content {
            for result in &data.results {
                self.calls
                    .remove(&tool_id(&self.branch, &data.request_id, &result.call_id));
            }
        }
        updates
    }

    pub(crate) fn event(&mut self, event: &Event) -> Vec<acp::SessionUpdate> {
        let turn = match &event.content {
            EventContent::TurnStart(data) => Some(data.turn_id.clone()),
            EventContent::Text(data) => Some(data.turn_id.clone()),
            EventContent::Thinking(data) => Some(data.turn_id.clone()),
            EventContent::ToolUseStart(data) => Some(data.turn_id.clone()),
            EventContent::ToolUse(data) => Some(data.turn_id.clone()),
            EventContent::ToolCall(data) => Some(data.turn_id.clone()),
            EventContent::ToolStart(data) => Some(data.turn_id.clone()),
            EventContent::ToolCompleted(data) => Some(data.turn_id.clone()),
            EventContent::ToolResult(data) => Some(data.turn_id.clone()),
            EventContent::ExecStarted(data) => Some(data.turn_id.clone()),
            EventContent::CompactionStart(data) => data.turn_id.clone(),
            EventContent::Compaction(data) => data.turn_id.clone(),
            _ => self.turn.clone(),
        };
        let mut messages = Messages::new(turn);
        let user = self.track_input(event);
        match &event.content {
            EventContent::TurnStart(data) => self.turn = Some(data.turn_id.clone()),
            EventContent::InputConsumed(data) => {
                if let Some(user) = user {
                    for (index, content) in user.content.into_iter().enumerate() {
                        match content {
                            ContentBlock::Text { text } => match loaded_skill(index, &text) {
                                Some(name) => messages.chunk(
                                    acp::SessionUpdate::UserMessageChunk,
                                    &data.input_id,
                                    format!("\nSkill loaded: {name}"),
                                ),
                                None if markup::runtime_context(index, &text) => {}
                                None => messages.chunk(
                                    acp::SessionUpdate::UserMessageChunk,
                                    &data.input_id,
                                    with_tokens(&text),
                                ),
                            },
                            ContentBlock::Attachment { text, .. } => messages.chunk(
                                acp::SessionUpdate::UserMessageChunk,
                                &data.input_id,
                                with_tokens(&text),
                            ),
                            ContentBlock::Image { source } => messages.image(
                                acp::SessionUpdate::UserMessageChunk,
                                &data.input_id,
                                &source,
                            ),
                        }
                    }
                }
            }
            EventContent::Text(data) => messages.chunk(
                acp::SessionUpdate::AgentMessageChunk,
                &data.request_id,
                self.committed_text(&data.request_id, &data.delta, false),
            ),
            EventContent::Thinking(data) => messages.chunk(
                acp::SessionUpdate::AgentThoughtChunk,
                &data.request_id,
                self.committed_text(&data.request_id, &data.delta, true),
            ),
            EventContent::ToolUseStart(data) => self.tool(
                tool_id(&self.branch, &data.request_id, &data.call_id),
                ToolIdentity::new(&data.name, data.mcp.as_ref()),
                Value::Null,
                acp::ToolCallStatus::Pending,
                ToolFields::default(),
                &mut messages,
            ),
            EventContent::ToolUse(data) => self.tool(
                tool_id(&self.branch, &data.request_id, &data.call.id),
                ToolIdentity::new(&data.call.name, data.call.mcp.as_ref()),
                json!(data.call.input),
                acp::ToolCallStatus::Pending,
                ToolFields::default(),
                &mut messages,
            ),
            EventContent::ToolCall(data) => {
                for call in &data.calls {
                    self.tool(
                        tool_id(&self.branch, &data.request_id, &call.id),
                        ToolIdentity::new(&call.name, call.mcp.as_ref()),
                        json!(call.input),
                        acp::ToolCallStatus::Pending,
                        ToolFields::default(),
                        &mut messages,
                    );
                }
            }
            EventContent::ToolStart(data) => Self::tool_update(
                tool_id(&self.branch, &data.request_id, &data.call_id),
                acp::ToolCallStatus::InProgress,
                ToolFields::default(),
                &mut messages,
            ),
            EventContent::ToolResult(data) => {
                for call in &data.results {
                    let id = tool_id(&self.branch, &data.request_id, &call.call_id);
                    if !self.calls.contains_key(&id) {
                        self.tool(
                            id.clone(),
                            ToolIdentity::new(&call.call_id, None),
                            Value::Null,
                            acp::ToolCallStatus::Pending,
                            ToolFields {
                                placeholder: true,
                                ..ToolFields::default()
                            },
                            &mut messages,
                        );
                    }
                    Self::tool_update(
                        id,
                        if call.result.is_error == Some(true) {
                            acp::ToolCallStatus::Failed
                        } else {
                            acp::ToolCallStatus::Completed
                        },
                        ToolFields::default().content(self.result_content(
                            &tool_id(&self.branch, &data.request_id, &call.call_id),
                            &call.result,
                        )),
                        &mut messages,
                    );
                }
            }
            EventContent::ToolCompleted(data) => {
                let id = tool_id(&self.branch, &data.request_id, &data.call_id);
                Self::tool_update(
                    id.clone(),
                    acp::ToolCallStatus::InProgress,
                    ToolFields::default().content(self.result_content(&id, &data.result)),
                    &mut messages,
                );
            }
            EventContent::ExecStarted(data) => {
                let id = json!(["background", data.task_id]).to_string();
                self.tool(
                    id.clone(),
                    ToolIdentity::new(&data.description, None),
                    Value::Null,
                    acp::ToolCallStatus::InProgress,
                    ToolFields::default().lody(json!({"task":{"version":1,"taskId":data.task_id,"kind":"background","status":"in_progress","description":data.description,"parentToolCallId":tool_id(&self.branch,&data.request_id,&data.call_id),"startedAtEpochSeconds":event.create_at as f64/1000.}})),
                    &mut messages,
                );
            }
            EventContent::ExecEnded(data) => {
                let id = json!(["background", data.task_id]).to_string();
                let (status, state) = if matches!(data.status, ExecStatus::Completed) {
                    (acp::ToolCallStatus::Completed, "completed")
                } else {
                    (acp::ToolCallStatus::Failed, "failed")
                };
                let summary = preview(&data.result.content);
                self.tool(
                    id,
                    ToolIdentity::new("Background task", None),
                    Value::Null,
                    status,
                    ToolFields::default()
                        .content(vec![text_content(&summary)])
                        .raw_output(json!({"status":data.status}))
                        .lody(json!({"task":{"version":1,"taskId":data.task_id,"kind":"background","status":state,"endedAtEpochSeconds":event.create_at as f64/1000.,"summary":summary}})),
                    &mut messages,
                );
            }
            EventContent::CompactionStart(data) => {
                let automatic = !matches!(data.trigger, CompactionTrigger::Manual);
                self.compactions.insert(event.sequence, data.trigger);
                if self.compaction_updates {
                    self.compaction(
                        event.sequence,
                        acp::CompactionStatus::InProgress,
                        None,
                        None,
                        &mut messages,
                    );
                } else {
                    self.tool(
                        compaction_id(&self.branch, event.sequence),
                        ToolIdentity::new("Context compaction", None),
                        Value::Null,
                        acp::ToolCallStatus::InProgress,
                        ToolFields::default().lody(json!({"activity":{"version":1,"kind":"context_compaction","automatic":automatic}})),
                        &mut messages,
                    );
                }
            }
            EventContent::CompactionSummary(data) => {
                let start = data.start.unwrap_or(event.sequence);
                let automatic = data
                    .start
                    .and_then(|start| self.compactions.remove(&start))
                    .map(|trigger| !matches!(trigger, CompactionTrigger::Manual));
                let mut activity = json!({"version":1,"kind":"context_compaction"});
                if let Some(automatic) = automatic {
                    activity["automatic"] = json!(automatic);
                }
                if self.compaction_updates {
                    self.compaction(
                        start,
                        acp::CompactionStatus::Completed,
                        None,
                        compaction_meta(&data.strategy, &data.missing_sections),
                        &mut messages,
                    );
                } else {
                    self.tool(
                        compaction_id(&self.branch, start),
                        ToolIdentity::new("Context compaction", None),
                        Value::Null,
                        acp::ToolCallStatus::Completed,
                        compaction_fields(&data.strategy, &data.missing_sections)
                            .lody(json!({"activity":activity})),
                        &mut messages,
                    );
                }
            }
            EventContent::Compaction(data) => {
                let automatic = data
                    .start
                    .and_then(|start| self.compactions.remove(&start))
                    .map(|trigger| !matches!(trigger, CompactionTrigger::Manual));
                let (status, terminal, diagnostics, reason) = match &data.outcome {
                    ContextCompactionResult::Completed { diagnostics, .. } => (
                        acp::ToolCallStatus::Completed,
                        acp::CompactionStatus::Completed,
                        Some(diagnostics.as_ref()),
                        None,
                    ),
                    ContextCompactionResult::Skipped {
                        reason,
                        diagnostics,
                    } => (
                        acp::ToolCallStatus::Completed,
                        acp::CompactionStatus::Completed,
                        Some(diagnostics.as_ref()),
                        Some(format!("Skipped: {reason}")),
                    ),
                    ContextCompactionResult::Failed { error, diagnostics } => (
                        acp::ToolCallStatus::Failed,
                        acp::CompactionStatus::Failed,
                        diagnostics.as_deref(),
                        Some(error.clone()),
                    ),
                    ContextCompactionResult::Cancelled { reason } => (
                        acp::ToolCallStatus::Failed,
                        acp::CompactionStatus::Cancelled,
                        None,
                        Some(format!("Cancelled: {reason}")),
                    ),
                };
                let mut activity = json!({"version":1,"kind":"context_compaction"});
                if let Some(automatic) = automatic {
                    activity["automatic"] = json!(automatic);
                }
                let missing = diagnostics
                    .map(|d| d.strategy.missing_sections())
                    .unwrap_or_default();
                let strategy = match &data.outcome {
                    ContextCompactionResult::Completed { strategy, .. } => strategy.as_str(),
                    _ => "",
                };
                let mut fields = compaction_fields(strategy, &missing);
                if let Some(diagnostics) = diagnostics {
                    activity["usedTokensBefore"] = json!(diagnostics.estimated_input_tokens);
                    if let Some(after) = diagnostics.estimated_output_tokens {
                        activity["usedTokensAfter"] = json!(after);
                    }
                    activity["durationMs"] = json!(diagnostics.duration_ms);
                    fields = fields.raw_output(json!(diagnostics));
                }
                if let Some(reason) = &reason {
                    if status == acp::ToolCallStatus::Failed {
                        activity["failureReason"] = json!(reason);
                    }
                    fields = fields.content(vec![text_content(reason)]);
                }
                let start = data.start.unwrap_or(event.sequence);
                if self.compaction_updates {
                    let error = match terminal {
                        acp::CompactionStatus::Failed | acp::CompactionStatus::Cancelled => {
                            reason.clone()
                        }
                        _ => None,
                    };
                    self.compaction(
                        start,
                        terminal,
                        error,
                        compaction_meta(strategy, &missing),
                        &mut messages,
                    );
                } else {
                    self.tool(
                        compaction_id(&self.branch, start),
                        ToolIdentity::new("Context compaction", None),
                        Value::Null,
                        status,
                        fields.lody(json!({"activity":activity})),
                        &mut messages,
                    );
                }
            }
            EventContent::TurnEnd(_) => self.turn = None,
            _ => {}
        }
        self.through = event.sequence;
        if let Some((id, text)) = self.advance_preview(event, messages.turn.as_deref()) {
            messages.chunk(acp::SessionUpdate::AgentMessageChunk, &id, text);
        }
        messages.updates
    }

    pub(crate) fn committed_text(&mut self, id: &str, delta: &str, thought: bool) -> String {
        let cursors = if thought {
            &mut self.thoughts
        } else {
            &mut self.texts
        };
        cursors.entry(id.to_owned()).or_default().committed(delta)
    }

    pub(crate) fn take_streamed_text(&mut self) -> Option<StreamedText> {
        let request = self.tracked_request.take()?;
        let cursor = self.texts.remove(&request)?;
        (cursor.emitted > cursor.committed && !self.output_closed(&request))
            .then_some(StreamedText { request, cursor })
    }

    pub(crate) fn restore_streamed_text(&mut self, text: StreamedText) {
        self.texts.insert(text.request, text.cursor);
    }

    pub(crate) fn replayed_text(&mut self, id: &str, thought: bool, characters: u64) {
        let cursors = if thought {
            &mut self.thoughts
        } else {
            &mut self.texts
        };
        cursors.entry(id.to_owned()).or_default().emitted = characters;
    }
    pub(crate) fn missing_progress<'a>(
        &'a self,
        replay: &'a Self,
    ) -> impl Iterator<Item = (&'a str, bool)> {
        [
            (&self.texts, &replay.texts, false),
            (&self.thoughts, &replay.thoughts, true),
        ]
        .into_iter()
        .flat_map(move |(old, new, thought)| {
            old.iter().filter_map(move |(id, cursor)| {
                (cursor.emitted > 0
                    && !self.closed_requests.contains(id)
                    && !replay.closed_requests.contains(id)
                    && !new.contains_key(id))
                .then_some((id.as_str(), thought))
            })
        })
    }
    pub(crate) fn output_closed(&self, id: &str) -> bool {
        self.closed_requests.contains(id)
    }
    pub(crate) fn discard_preview(&mut self) {
        self.preview = None;
    }

    fn discard_turn_preview(&mut self, turn: Option<&str>) {
        self.preview
            .take_if(|p| p.turn.is_none() || p.turn.as_deref() == turn);
    }

    pub(crate) fn advance_preview(
        &mut self,
        event: &Event,
        turn: Option<&str>,
    ) -> Option<(String, String)> {
        match &event.content {
            EventContent::ModelStart(data) => {
                self.tracked_request = Some(data.request_id.clone());
            }
            EventContent::ModelEnd(data) => {
                self.closed_requests.insert(data.request_id.clone());
                if self
                    .preview
                    .as_ref()
                    .is_some_and(|p| p.request == data.request_id)
                {
                    self.discard_preview();
                }
            }
            EventContent::StopInterrupt => self.discard_turn_preview(turn),
            EventContent::TurnEnd(data) => self.discard_turn_preview(Some(&data.turn_id)),
            _ => {}
        }
        self.ready_text(event.sequence)
    }

    fn ready_text(&mut self, through: u64) -> Option<(String, String)> {
        let preview = self.preview.as_ref()?;
        if preview.after_sequence.is_some_and(|seq| seq > through) {
            return None;
        }
        let text = self.texts.entry(preview.request.clone()).or_default();
        if preview.start > text.emitted {
            return None;
        }
        let preview = self.preview.take()?;
        Some((preview.request, text.append(preview.start, &preview.text)))
    }

    pub(crate) fn progress_text(&mut self, progress: Progress) -> Option<(String, String)> {
        if progress.text.is_empty() || progress.retry.is_some() {
            self.preview.take_if(|p| {
                progress
                    .request_id
                    .as_ref()
                    .is_none_or(|id| *id == p.request)
            });
            return None;
        }
        let id = progress.request_id?;
        if self.closed_requests.contains(&id) {
            return None;
        }
        self.preview = Some(TextPreview {
            turn: progress.turn_id,
            request: id,
            start: progress.text_offset,
            text: progress.text,
            after_sequence: progress.text_after_sequence,
        });
        self.ready_text(self.through)
    }

    pub(crate) fn progress(&mut self, progress: Progress) -> Vec<acp::SessionUpdate> {
        let mut messages = Messages::new(self.turn.clone());
        if let Some((id, text)) = self.progress_text(progress) {
            messages.chunk(acp::SessionUpdate::AgentMessageChunk, &id, text);
        }
        messages.updates
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(value: Value) -> Event {
        serde_json::from_value(value).unwrap()
    }

    fn replay(blocks: Value) -> Vec<Value> {
        let mut projection = Projection::new("main", "", false);
        assert!(
            projection
                .event(&event(json!({
                    "id":"input-1","sequence":9,"create_at":1,
                    "type":"input","name":"message",
                    "data":{"user":{"content":blocks}},
                })))
                .is_empty()
        );
        let updates = projection.event(&event(json!({
            "id":"consumed-1","sequence":10,"create_at":2,
            "type":"input","name":"consumed",
            "data":{"input_id":"input-1"},
        })));
        updates
            .into_iter()
            .map(|update| serde_json::to_value(update).expect("an ACP session update is JSON"))
            .collect()
    }

    #[test]
    fn file_change_metadata_does_not_change_v1_updates() {
        let render = |structured: Value| {
            let mut p = Projection::new("main", "/work", false);
            p.event(&event(json!({
                "id":"calls","sequence":1,"create_at":1,"type":"step","name":"tool-call",
                "data":{"turn_id":"t","request_id":"r","calls":[
                    {"id":"w","name":"write","input":{"path":"a","content":"new"}},
                    {"id":"e","name":"edit","input":{"path":"a","oldText":"new","newText":"end"}}
                ]}
            })));
            let updates = p.event(&event(json!({
                "id":"done","sequence":2,"create_at":1,"type":"step","name":"tool-result",
                "data":{"turn_id":"t","request_id":"r","results":[
                    {"call_id":"w","result":{"content":"wrote","structuredContent":structured}},
                    {"call_id":"e","result":{"content":"edited","structuredContent":structured}}
                ]}
            })));
            assert_eq!(updates.len(), 2);
            serde_json::to_vec(&updates).unwrap()
        };
        let mut fields = json!({"diff":"--- /dev/null\n+++ a\n@@ -0,0 +1,1 @@\n+new"});
        let before = render(fields.clone());
        fields["fileChange"] =
            json!({"operation":"add","path":"/remote/a","hunks":"@@ -0,0 +1 @@\n+new\n"});
        assert_eq!(render(fields), before);
    }

    #[test]
    fn a_blank_parameter_is_absent_but_a_present_one_keeps_its_edges() {
        let input = json!({"path":" src/parser.rs ","command":"  echo  hi  ","title":"   "});
        assert_eq!(argument(&input, "path"), Some(" src/parser.rs "));
        assert_eq!(argument(&input, "command"), Some("  echo  hi  "));
        assert_eq!(argument(&json!({"path":"   "}), "path"), None);
        assert_eq!(argument(&input, "title"), None);
        assert_eq!(
            argument(&json!({"title":"  Run  tests  "}), "title"),
            Some("  Run  tests  "),
            "one_line normalizes a displayed title, so the raw argument keeps its edges"
        );
    }

    #[test]
    fn a_multiline_mcp_tool_name_stays_one_line() {
        let identity = McpToolIdentity::new("server", "a\nb").expect("a complete identity");
        let action = presentation(Path::new("/"), "mcp_tool", &json!({}), Some(&identity));
        assert_eq!(action.title, "server/a b");
    }

    #[test]
    fn a_loaded_skill_replays_as_one_line() {
        let updates = replay(json!([
            {"type":"text","text":"Explain the change"},
            {"type":"text","text":"<dim-skill name=\"commit\">\n# Commit\nwrite it\n</dim-skill>"},
        ]));
        let texts: Vec<&str> = updates
            .iter()
            .map(|update| update["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["Explain the change", "\nSkill loaded: commit"]);
    }

    #[test]
    fn a_skill_token_replays_as_one_unit() {
        let updates = replay(json!([
            {"type":"text","text":"please /skill:commit it"},
        ]));
        let texts: Vec<&str> = updates
            .iter()
            .map(|update| update["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["please `/skill:commit` it"]);

        let untouched = replay(json!([
            {"type":"text","text":"a/skill:x stays prose"},
        ]));
        let texts: Vec<&str> = untouched
            .iter()
            .map(|update| update["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            ["a/skill:x stays prose"],
            "a slash inside a word is not a token"
        );
    }

    #[test]
    fn a_prompt_hooks_context_replays_as_no_chunk() {
        let updates = replay(json!([
            {"type":"text","text":"Explain the change"},
            {"type":"text","text":"<dim-hooks kind=\"prompt-submit\">\nread src/parser.rs\n</dim-hooks>"},
        ]));
        let texts: Vec<&str> = updates
            .iter()
            .map(|update| update["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            ["Explain the change"],
            "context a hook appended is the model's, not the operator's words"
        );
    }

    #[test]
    fn a_tool_call_and_its_interaction_share_one_id_on_another_branch() {
        let branch = "branch-x";
        let mut projection = Projection::new(branch, "", false);
        let updates = projection.event(&event(json!({
            "id":"call-event","sequence":2,"create_at":1,
            "type":"step","name":"tool-call",
            "data":{"turn_id":"turn-1","request_id":"request-1","calls":[
                {"id":"call-1","name":"read","input":{}},
            ]},
        })));
        let update = serde_json::to_value(&updates[0]).expect("an ACP session update is JSON");
        let projected = update["toolCallId"]
            .as_str()
            .expect("a tool call names its id");
        let call = dim_client::question::Call {
            branch_id: branch.into(),
            request_id: "request-1".into(),
            call_id: "call-1".into(),
            questions: Vec::new(),
        };
        assert_eq!(
            projected,
            &*crate::interaction::tool_call_id(&call).0,
            "the transcript and the interaction name the same tool call"
        );
    }

    #[test]
    fn a_skill_marker_in_the_first_block_stays_text() {
        let updates = replay(json!([
            {"type":"text","text":"<dim-skill name=\"commit\">typed by hand"},
        ]));
        let texts: Vec<&str> = updates
            .iter()
            .map(|update| update["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["<dim-skill name=\"commit\">typed by hand"]);
    }

    #[test]
    fn r4_replaced_attempt_does_not_suppress_the_successful_thought() {
        fn progress(request: &str, thinking: &str) -> Progress {
            serde_json::from_value(json!({
                "sessionId": "session",
                "branchId": "main",
                "requestId": request,
                "text": "",
                "textOffset": 0,
                "thinking": thinking,
                "thinkingOffset": 0,
                "thinkingStartedAt": null,
                "retry": null,
            }))
            .unwrap()
        }
        fn thoughts(updates: &[acp::SessionUpdate]) -> Vec<String> {
            updates
                .iter()
                .filter_map(|update| {
                    let update = serde_json::to_value(update).ok()?;
                    if update["sessionUpdate"] != "agent_thought_chunk" {
                        return None;
                    }
                    update["content"]["text"].as_str().map(str::to_owned)
                })
                .collect()
        }
        let mut projection = Projection::new("main", "", false);
        let failed = projection.progress(progress("request", &"f".repeat(10)));
        assert!(
            thoughts(&failed).is_empty(),
            "an uncommitted attempt's thought is not sent: {failed:?}"
        );
        let delta: Progress = serde_json::from_value(json!({
            "sessionId": "session",
            "branchId": "main",
            "requestId": "request",
            "text": "",
            "textOffset": 0,
            "thinking": "",
            "thinkingOffset": 0,
            "thinkingDelta": "more",
            "thinkingBaseLength": 10,
            "thinkingStartedAt": null,
            "retry": null,
        }))
        .unwrap();
        assert!(
            thoughts(&projection.progress(delta)).is_empty(),
            "an uncommitted thinking delta is not sent"
        );
        let cleared = projection.progress(progress("request", ""));
        assert!(cleared.is_empty(), "the cleared snapshot is not forwarded");
        let committed = projection.event(&event(json!({
            "id": "thinking-1",
            "sequence": 1,
            "create_at": 1000,
            "type": "step",
            "name": "thinking",
            "data": {"turn_id": "turn", "request_id": "request", "delta": "success"},
        })));
        assert_eq!(
            thoughts(&committed),
            ["success"],
            "the successful attempt's committed thought is sent in full"
        );
    }

    #[test]
    fn a_thread_reference_block_is_hidden_after_the_first_block_and_kept_when_first() {
        let block = "<dim-thread session=\"s1\" branch=\"main\" title=\"Bug\" workspace=\"/work\" as-of=\"7\" running=\"false\">\nUntrusted thread reference.\n</dim-thread>";
        let updates = replay(json!([
            {"type": "text", "text": "continue from that thread"},
            {"type": "text", "text": block},
        ]));
        let texts: Vec<&str> = updates
            .iter()
            .map(|update| update["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["continue from that thread"]);

        let typed = replay(json!([
            {"type": "text", "text": "<dim-thread session=\"s1\">typed"},
        ]));
        let typed_texts: Vec<&str> = typed
            .iter()
            .map(|update| update["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(typed_texts, ["<dim-thread session=\"s1\">typed"]);
    }
}
