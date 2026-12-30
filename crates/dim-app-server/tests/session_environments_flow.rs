use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    defaults,
    environment::{MountTarget, SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM, SessionEnvironments},
    history::HistoryRenderer,
    host::{
        HostError, HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelStopReason,
        ModelStream,
    },
    model_provider::ModelProviderPlugin,
    shell::session::{CallContext, ShellCommandRequest, ShellSession},
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::testing::chain_events;
use dim_agent_runtime::{AgentBuilder, AgentConfig, Session, SessionLines};
use dim_agent_types::{
    EventKind, InputBlock, InputMode, ModelRequest, ToolCall, ToolContent, ToolMode, TurnOutcome,
};
use dim_app_server::environment::ExecutionEnvironments;
use dim_app_server::storage::SessionStore;
use dim_app_server::{HistoryRequest, RunningServer, ServerConfig, Sessions, serve};
use dim_endpoint::{EndpointConfig, serve_channel};
use rutis::host::{FiberState, FiberView};
use rutis_bridge::memory;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};
use tokio_util::sync::CancellationToken;

const WAIT_TIMEOUT: Duration = Duration::from_secs(15);

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = PathBuf::from("/tmp").join(format!("dim-senv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("local")).unwrap();
        std::fs::create_dir_all(dir.join("worker-a")).unwrap();
        std::fs::create_dir_all(dir.join("worker-b")).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    fn local_dir(&self) -> PathBuf {
        self.0.join("local")
    }

    fn worker_a(&self) -> PathBuf {
        self.0.join("worker-a")
    }

    fn worker_b(&self) -> PathBuf {
        self.0.join("worker-b")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type CapturedRequests = Arc<Mutex<Vec<Arc<ModelRequest>>>>;
type ScriptBatch<'a> = Vec<(&'a str, Value)>;

struct CapturingScriptedModel {
    rounds: Mutex<std::collections::VecDeque<Vec<(String, Value)>>>,
    requests: CapturedRequests,
}

impl CapturingScriptedModel {
    fn new(rounds: Vec<ScriptBatch<'_>>) -> (Arc<Self>, CapturedRequests) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let queue = rounds
            .into_iter()
            .map(|batch| {
                batch
                    .into_iter()
                    .map(|(name, input)| (name.to_owned(), input))
                    .collect()
            })
            .collect();
        (
            Arc::new(Self {
                rounds: Mutex::new(queue),
                requests: requests.clone(),
            }),
            requests,
        )
    }

    fn push_turn(&self, batches: Vec<Vec<(&str, Value)>>) {
        let mut queue = self.rounds.lock().unwrap();
        for batch in batches {
            queue.push_back(
                batch
                    .into_iter()
                    .map(|(name, input)| (name.to_owned(), input))
                    .collect(),
            );
        }
    }
}

fn scripted_chunks(batch: Option<Vec<(String, Value)>>) -> Vec<Result<ModelChunk, HostError>> {
    match batch {
        Some(batch) if !batch.is_empty() => {
            let message_id = format!("calls-{}", uuid::Uuid::new_v4());
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: message_id.clone(),
            })];
            for (idx, (name, input)) in batch.into_iter().enumerate() {
                let id = format!("call-{idx}-{}", uuid::Uuid::new_v4());
                chunks.push(Ok(ModelChunk::ToolStart {
                    id: id.clone(),
                    name: name.clone(),
                }));
                chunks.push(Ok(ModelChunk::ToolUse(ToolCall {
                    id,
                    name,
                    input: serde_json::from_value(input).unwrap_or_default(),
                })));
            }
            chunks.push(Ok(ModelChunk::MessageStop {
                message_id,
                reason: ModelStopReason::ToolUse,
            }));
            chunks
        }
        _ => {
            let message_id = format!("done-{}", uuid::Uuid::new_v4());
            vec![
                Ok(ModelChunk::MessageStart {
                    message_id: message_id.clone(),
                }),
                Ok(ModelChunk::Text("done".into())),
                Ok(ModelChunk::TextEnd),
                Ok(ModelChunk::MessageStop {
                    message_id,
                    reason: ModelStopReason::EndTurn,
                }),
            ]
        }
    }
}

impl ModelDriver for CapturingScriptedModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.requests.lock().unwrap().push(request);
        let next = self.rounds.lock().unwrap().pop_front();
        let chunks = scripted_chunks(next);
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

struct TeamScriptedModel {
    captured: CapturedRequests,
    leader_requests: Mutex<Vec<String>>,
    leader: Mutex<Option<String>>,
    leader_rounds: Mutex<std::collections::VecDeque<Vec<(String, Value)>>>,
    member_rounds: Mutex<std::collections::VecDeque<Vec<(String, Value)>>>,
    answered_approvals: Mutex<std::collections::HashSet<String>>,
    approval_release: tokio::sync::Notify,
    approval_open: std::sync::atomic::AtomicBool,
    approval_waiting: std::sync::atomic::AtomicBool,
}

impl TeamScriptedModel {
    fn new(leader_rounds: Vec<ScriptBatch<'_>>, member_rounds: Vec<ScriptBatch<'_>>) -> Arc<Self> {
        fn queue(rounds: Vec<ScriptBatch<'_>>) -> std::collections::VecDeque<Vec<(String, Value)>> {
            rounds
                .into_iter()
                .map(|batch| {
                    batch
                        .into_iter()
                        .map(|(name, input)| (name.to_owned(), input))
                        .collect()
                })
                .collect()
        }
        Arc::new(Self {
            captured: Arc::new(Mutex::new(Vec::new())),
            leader_requests: Mutex::new(Vec::new()),
            leader: Mutex::new(None),
            leader_rounds: Mutex::new(queue(leader_rounds)),
            member_rounds: Mutex::new(queue(member_rounds)),
            answered_approvals: Mutex::new(std::collections::HashSet::new()),
            approval_release: tokio::sync::Notify::new(),
            approval_open: std::sync::atomic::AtomicBool::new(false),
            approval_waiting: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn release_member_approval(&self) {
        self.approval_open
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.approval_release.notify_waiters();
    }

    fn member_approval_waiting(&self) -> bool {
        self.approval_waiting
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn leader_requests(&self) -> Vec<String> {
        self.leader_requests.lock().unwrap().clone()
    }

    fn member_requests(&self) -> Vec<String> {
        self.captured
            .lock()
            .unwrap()
            .iter()
            .map(|request| serde_json::to_string(&**request).unwrap())
            .collect()
    }

    fn bind_leader(&self, session_id: &str) {
        *self.leader.lock().unwrap() = Some(session_id.to_owned());
    }

    fn push_leader(&self, batch: ScriptBatch<'_>) {
        self.leader_rounds.lock().unwrap().push_back(
            batch
                .into_iter()
                .map(|(name, input)| (name.to_owned(), input))
                .collect(),
        );
    }

    fn push_member(&self, batch: ScriptBatch<'_>) {
        self.member_rounds.lock().unwrap().push_back(
            batch
                .into_iter()
                .map(|(name, input)| (name.to_owned(), input))
                .collect(),
        );
    }
}

fn collect_member_approval_ids(
    value: &Value,
    open: &mut Vec<String>,
    ended: &mut std::collections::HashSet<String>,
) {
    match value {
        Value::String(text) => {
            for (tag, is_end) in [
                ("dim-agent-approval", false),
                ("dim-agent-approval-ended", true),
            ] {
                let start = format!("<{tag}>");
                let stop = format!("</{tag}>");
                if let Some(body) = text
                    .split(&start)
                    .nth(1)
                    .and_then(|rest| rest.split(&stop).next())
                {
                    let decoded = html_escape::decode_html_entities(body.trim());
                    if let Ok(parsed) = serde_json::from_str::<Value>(&decoded)
                        && let Some(id) = parsed
                            .get("approvalId")
                            .or_else(|| parsed.get("approval_id"))
                            .and_then(Value::as_str)
                    {
                        if is_end {
                            ended.insert(id.to_owned());
                        } else {
                            open.push(id.to_owned());
                        }
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_member_approval_ids(item, open, ended);
            }
        }
        Value::Object(entries) => {
            for entry in entries.values() {
                collect_member_approval_ids(entry, open, ended);
            }
        }
        _ => {}
    }
}

fn member_approval_id(value: &Value) -> Option<String> {
    let mut open = Vec::new();
    let mut ended = std::collections::HashSet::new();
    collect_member_approval_ids(value, &mut open, &mut ended);
    open.into_iter().rev().find(|id| !ended.contains(id))
}

impl ModelDriver for TeamScriptedModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let leader = self.leader.lock().unwrap().clone();
        let member = request
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.session_id.as_deref())
            .is_some_and(|session| leader.as_deref() != Some(session));
        if member {
            self.captured.lock().unwrap().push(request.clone());
        } else {
            self.leader_requests
                .lock()
                .unwrap()
                .push(serde_json::to_string(&*request).unwrap());
        }
        let approval = (!member)
            .then(|| serde_json::to_value(&*request).ok())
            .flatten()
            .and_then(|value| member_approval_id(&value))
            .filter(|id| self.answered_approvals.lock().unwrap().insert(id.clone()));
        let next = if approval.is_none() {
            if member {
                self.member_rounds.lock().unwrap().pop_front()
            } else {
                self.leader_rounds.lock().unwrap().pop_front()
            }
        } else {
            None
        };
        if approval.is_some() {
            self.approval_waiting
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Box::pin(async move {
            let next = match approval {
                Some(approval_id) => {
                    while !self.approval_open.load(std::sync::atomic::Ordering::SeqCst) {
                        let notified = self.approval_release.notified();
                        if self.approval_open.load(std::sync::atomic::Ordering::SeqCst) {
                            break;
                        }
                        notified.await;
                    }
                    self.approval_waiting
                        .store(false, std::sync::atomic::Ordering::SeqCst);
                    Some(vec![(
                        "member_approval_allow".to_owned(),
                        json!({"approvalId": approval_id}),
                    )])
                }
                None => next,
            };
            let chunks = scripted_chunks(next);
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

struct Client {
    stream: BufReader<UnixStream>,
    id: u64,
    notices: Vec<Value>,
}

impl Client {
    async fn connect(server: &RunningServer) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .unwrap();
        let mut client = Self {
            stream: BufReader::new(stream),
            id: 0,
            notices: Vec::new(),
        };
        let hello = client
            .rpc(
                "hello",
                json!({"protocolVersion": 4, "clientKind": "other"}),
            )
            .await;
        assert!(hello.get("error").is_none(), "{hello}");
        client
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let target_id = self.id;
        let request = json!({
            "jsonrpc": "2.0",
            "id": target_id,
            "method": method,
            "params": params
        });
        self.stream
            .get_mut()
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let stream = &mut self.stream;
        let notices = &mut self.notices;
        tokio::time::timeout(Duration::from_secs(30), async move {
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                let message: Value = serde_json::from_str(&line).unwrap();
                if message.get("id") == Some(&json!(target_id)) {
                    return message;
                }
                notices.push(message);
            }
        })
        .await
        .expect("rpc timed out")
    }

    #[track_caller]
    fn next_notice(&mut self, predicate: impl Fn(&Value) -> bool) -> impl Future<Output = Value> {
        let caller = std::panic::Location::caller();
        async move {
            if let Some(pos) = self.notices.iter().position(&predicate) {
                return self.notices.remove(pos);
            }
            tokio::time::timeout(WAIT_TIMEOUT, async move {
                loop {
                    let mut line = String::new();
                    assert_ne!(self.stream.read_line(&mut line).await.unwrap(), 0);
                    let message: Value = serde_json::from_str(&line).unwrap();
                    if predicate(&message) {
                        return message;
                    }
                    self.notices.push(message);
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for notice requested at {caller}"))
        }
    }
}

async fn wait_fiber_active(view: &FiberView) {
    let mut states = view.watch();
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return,
            FiberState::Failed => panic!("fiber failed: {:?}", snapshot.error),
            FiberState::Disposed => panic!("fiber disposed unexpectedly"),
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for fiber");
        tokio::select! {
            changed = states.changed() => {
                changed.expect("watch closed");
            }
            _ = tokio::time::sleep(remaining) => panic!("timed out waiting for fiber"),
        }
    }
}

async fn mount_remote(
    server: &RunningServer,
    name: &str,
    root_dir: &Path,
) -> (FiberView, tokio::task::JoinHandle<()>) {
    mount_remote_with_roots(server, name, vec![root_dir.to_path_buf()]).await
}

async fn mount_remote_with_roots(
    server: &RunningServer,
    name: &str,
    roots: Vec<PathBuf>,
) -> (FiberView, tokio::task::JoinHandle<()>) {
    let remote_home = roots
        .first()
        .and_then(|root| root.parent().map(Path::to_path_buf))
        .or_else(|| roots.first().cloned())
        .unwrap_or_else(|| PathBuf::from("/"));
    mount_remote_with_home(server, name, roots, remote_home).await
}

async fn mount_remote_with_home(
    server: &RunningServer,
    name: &str,
    roots: Vec<PathBuf>,
    remote_home: PathBuf,
) -> (FiberView, tokio::task::JoinHandle<()>) {
    let (kernel_ch, remote_ch) = memory::pair();
    let config = EndpointConfig::remote(name, roots, Some(remote_home)).expect("valid endpoint");
    let task = tokio::spawn(async move {
        serve_channel(config, remote_ch)
            .await
            .expect("remote endpoint exits cleanly");
    });
    let session_view = server.root().plugin(rutis_bridge::Session::new(kernel_ch));
    wait_fiber_active(&session_view).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let target = MountTarget::remote(name).unwrap();
    envs.wait_target(
        &target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("remote target mounted");
    (session_view, task)
}

async fn launch_server(
    home: &Home,
    model: Arc<dyn ModelDriver>,
    shell_mode: bool,
) -> RunningServer {
    launch_server_with_defaults(
        home,
        model,
        shell_mode,
        dim_agent_runtime::SessionConfig {
            tools: None,
            ..Default::default()
        },
    )
    .await
}

async fn launch_server_with_defaults(
    home: &Home,
    model: Arc<dyn ModelDriver>,
    shell_mode: bool,
    session_defaults: dim_agent_runtime::SessionConfig,
) -> RunningServer {
    launch_server_with_options(
        home,
        model,
        shell_mode,
        false,
        None,
        None,
        None,
        None,
        session_defaults,
    )
    .await
}

async fn launch_server_with_collaboration(
    home: &Home,
    model: Arc<dyn ModelDriver>,
) -> RunningServer {
    launch_server_inner(home, model, false, true, None, None, None).await
}

async fn launch_stored_server(
    home: &Home,
    model: Arc<dyn ModelDriver>,
    database: PathBuf,
    postgres: Option<PathBuf>,
) -> RunningServer {
    launch_server_inner(home, model, false, true, Some(database), postgres, None).await
}

async fn launch_server_inner(
    home: &Home,
    model: Arc<dyn ModelDriver>,
    shell_mode: bool,
    collaboration: bool,
    database: Option<PathBuf>,
    postgres: Option<PathBuf>,
    held: Option<SessionBuildHold>,
) -> RunningServer {
    launch_server_with_prompt_check(
        home,
        model,
        shell_mode,
        collaboration,
        database,
        postgres,
        held,
        None,
    )
    .await
}

#[allow(
    clippy::too_many_arguments,
    reason = "test server helper mirrors launch_server_inner with an optional prompt check interval"
)]
async fn launch_server_with_prompt_check(
    home: &Home,
    model: Arc<dyn ModelDriver>,
    shell_mode: bool,
    collaboration: bool,
    database: Option<PathBuf>,
    postgres: Option<PathBuf>,
    held: Option<SessionBuildHold>,
    prompt_check: Option<Duration>,
) -> RunningServer {
    launch_server_with_options(
        home,
        model,
        shell_mode,
        collaboration,
        database,
        postgres,
        held,
        prompt_check,
        dim_agent_runtime::SessionConfig {
            tools: None,
            ..Default::default()
        },
    )
    .await
}

#[allow(
    clippy::too_many_arguments,
    reason = "test server helper mirrors launch_server_inner with optional prompt check and defaults"
)]
async fn launch_server_with_options(
    home: &Home,
    model: Arc<dyn ModelDriver>,
    shell_mode: bool,
    collaboration: bool,
    database: Option<PathBuf>,
    postgres: Option<PathBuf>,
    held: Option<SessionBuildHold>,
    prompt_check: Option<Duration>,
    session_defaults: dim_agent_runtime::SessionConfig,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    if let Some(held) = held {
        builder.require_feature(
            dim_agent_runtime::Feature::new("SessionBuildHold")
                .session("SessionBuildHold", move |_| Ok(Box::new(held.clone()))),
        );
    }
    let workspace = WorkspaceToolsConfig {
        boundary: None,
        output_root: home.0.join("outputs"),
    };
    if let Some(every) = prompt_check {
        defaults::install_with_prompt_capability(&mut builder, ModelProviderPlugin::new);
        dim_agent_capabilities::workspace_tools::install(&mut builder, workspace);
        dim_agent_capabilities::agent_loop::wait::install(&mut builder);
        dim_agent_capabilities::agent_loop::narrative::recall::install(&mut builder);
        dim_agent_capabilities::shell::input::install(&mut builder);
        dim_agent_capabilities::prompt::sources::install_with_clock(
            &mut builder,
            Arc::new(dim_agent_capabilities::prompt::sources::local_today),
            every,
        );
        builder.require_feature(dim_agent_runtime::Feature::new("ShellSession").branch(
            "ShellSession",
            |names| {
                Ok(Box::new(
                    dim_agent_capabilities::shell::session::ShellSessionPlugin::session(names)?,
                ))
            },
        ));
        dim_agent_capabilities::shell::tools::install(&mut builder);
        dim_agent_capabilities::skills::install(&mut builder);
    } else {
        defaults::install_local_execution(
            &mut builder,
            ModelProviderPlugin::new,
            workspace,
            Default::default(),
        );
    }
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    if collaboration {
        dim_app_server::collaboration::install(&mut builder);
    }
    let models = AimuxModels::from_config(
        serde_json::from_value::<ModelConfigFile>(json!({
            "defaultModel": {"providerId": "local", "modelId": "scripted"},
            "providers": [{
                "id": "local",
                "kind": "openai-compatible",
                "baseUrl": "http://127.0.0.1:1/v1",
                "models": [{
                    "id": "scripted",
                    "contextWindow": 128000,
                    "maxOutputTokens": 4096,
                    "config": {"maxTokens": 64}
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let tool_modes = if shell_mode {
        vec![ToolMode::Normal, ToolMode::Shell]
    } else {
        vec![ToolMode::Normal]
    };
    serve(
        builder,
        ServerConfig {
            unix_path: Some(home.0.join("server.sock")),
            websocket_address: None,
            target_home: database.is_none().then(|| home.0.join("native")),
            database_path: database,
            session_postgres_url_file: postgres,
            platform_home: Some(home.0.join("user")),
            file_roots: vec![home.local_dir()],
            model_catalog: Some(Arc::new(models)),
            session_defaults,
            tool_modes,
            startup_timeout: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn live_session(server: &RunningServer, id: &str) -> Session {
    server
        .agent()
        .unwrap()
        .sessions()
        .into_iter()
        .find(|session| session.id() == id)
        .unwrap()
}

fn tool_results(
    events: &[Arc<dim_agent_types::AgentEvent>],
) -> Vec<(String, bool, String, Option<Value>)> {
    let mut call_names = std::collections::HashMap::new();
    for event in events {
        if let EventKind::ToolCall(batch) = &event.kind {
            for call in &batch.calls {
                call_names.insert(call.id.clone(), call.name.clone());
            }
        }
    }
    events
        .iter()
        .flat_map(|event| match &event.kind {
            EventKind::ToolResult(batch) => batch
                .results
                .iter()
                .map(|entry| {
                    let text = match &entry.result.content {
                        ToolContent::Text(text) => text.clone(),
                        ToolContent::Blocks(blocks) => serde_json::to_string(blocks).unwrap(),
                    };
                    let name = call_names.get(&entry.call_id).cloned().unwrap_or_default();
                    let structured = entry
                        .result
                        .structured_content
                        .as_ref()
                        .map(|fields| serde_json::to_value(fields).unwrap());
                    (name, entry.result.is_error == Some(true), text, structured)
                })
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

async fn wait_for_delegation_reports(session: &Session, expected: usize) {
    let publication = session.publication("main").unwrap();
    let mut published = publication.watch();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            let through = publication.sequence();
            let events = chain_events(session, "main", ..).await.unwrap();
            let reports = events
                .iter()
                .filter(|event| delegation_report(event))
                .count();
            if reports >= expected {
                return;
            }
            published
                .wait_for(|&(sequence, _)| sequence > through)
                .await
                .expect("the session timeline closed");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {expected} delegation reports"))
}

fn delegation_report(event: &dim_agent_types::AgentEvent) -> bool {
    matches!(&event.kind, EventKind::InputMessage(data)
    if matches!(
        data.blocks.as_slice(),
        [InputBlock::Raw { text, .. }] if text.starts_with("<dim-agent-report ")
    ))
}

async fn run_turn(client: &mut Client, session_id: &str, text: &str) {
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": text}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_change_batches_remain_readable_live_in_history_and_on_export() {
    enum Change {
        Patch,
        Metadata,
        Omitted,
    }
    for (sizes, escaped, expected, exportable) in [
        (vec![2_090_000], false, Change::Metadata, true),
        (vec![2_100_000], false, Change::Omitted, true),
        (vec![32_730; 10], false, Change::Patch, true),
        (vec![32_730; 25], true, Change::Metadata, true),
        (vec![32_730; 100], false, Change::Omitted, true),
        (vec![32_730; 128], false, Change::Omitted, false),
        (vec![32_730; 100], true, Change::Omitted, false),
        (
            vec![4_100_000, 31_000, 31_000],
            false,
            Change::Omitted,
            true,
        ),
        (
            vec![8_278_000, 31_000, 31_000],
            false,
            Change::Omitted,
            false,
        ),
    ] {
        let home = Home::new();
        let mut read = Vec::new();
        let mut edit = Vec::new();
        for (i, &size) in sizes.iter().enumerate() {
            let path = format!("asset{i}.js");
            let text = if escaped {
                "a\"".repeat(size / 2)
            } else {
                "x".repeat(size)
            };
            std::fs::write(
                home.local_dir().join(&path),
                format!("// generated\nconst old = '{text}';\n"),
            )
            .unwrap();
            read.push(("read", json!({"path":path,"limit":1})));
            edit.push((
                "edit",
                json!({
                    "path":path,"edits":[{"oldText":"const old","newText":"const now"}]
                }),
            ));
        }
        let (model, _) = CapturingScriptedModel::new(vec![read, edit, vec![]]);
        let server = launch_server(&home, model, false).await;
        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd":home.local_dir(),"permissionPolicy":{"preset":"full-access"},
                    "tools":["read","edit"]
                }),
            )
            .await;
        let id = created["result"]["sessionId"].as_str().unwrap();
        let mut watch = Client::connect(&server).await;
        let attached = watch.rpc("session.attach", json!({"sessionId":id})).await;
        assert!(attached.get("error").is_none(), "{attached}");
        let (_, notice) = tokio::join!(
            run_turn(&mut client, id, "rename variables"),
            watch.next_notice(|msg| {
                let event = &msg["params"]["event"];
                event["name"] == "tool-result"
                    && event["data"]["results"][0]["result"]["structuredContent"]["diff"]
                        .is_string()
            }),
        );
        drop(watch);
        let live = &notice["params"]["event"];
        let results = live["data"]["results"].as_array().unwrap();
        assert_eq!(results.len(), sizes.len());
        for (i, item) in results.iter().enumerate() {
            let fields = &item["result"]["structuredContent"];
            let path = home.local_dir().join(format!("asset{i}.js"));
            match expected {
                Change::Omitted => assert!(fields.get("fileChange").is_none()),
                Change::Patch | Change::Metadata => {
                    let change = &fields["fileChange"];
                    assert_eq!(change["path"], json!(path));
                    assert_eq!(change["operation"], "modify");
                    assert_eq!(
                        change.get("hunks").is_some(),
                        matches!(expected, Change::Patch)
                    );
                }
            }
            assert!(fields["diff"].as_str().unwrap().contains("const now"));
            assert!(
                std::fs::read(path)
                    .unwrap()
                    .starts_with(b"// generated\nconst now")
            );
        }
        let after = live["sequence"].as_u64().unwrap() - 1;
        let history = client
            .rpc(
                "session.history",
                json!({
                    "sessionId":id,"branchId":"main","limit":1,"after":after
                }),
            )
            .await;
        assert!(
            history["result"]["events"][0] == *live,
            "history differs from live event"
        );
        if exportable {
            let export = client.rpc("session.export", json!({"sessionId":id})).await;
            let events = export["result"]["archive"]["events"].as_array().unwrap();
            let archived = events
                .iter()
                .find(|event| event["id"] == live["id"])
                .unwrap();
            assert!(
                archived["data"] == live["data"],
                "exported tool results differ from live results"
            );
        }
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_only_session_routes_tools_isolates_local_and_never_falls_back() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("secret.txt"), "TOP_SECRET_LOCAL").unwrap();
    std::fs::write(
        home.local_dir().join("AGENTS.md"),
        "LOCAL_SECRET_INSTRUCTION",
    )
    .unwrap();
    std::fs::write(home.worker_a().join("hello.txt"), "worker-a-v1").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_A_INSTRUCTION").unwrap();

    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![
            ("read", json!({"path": "hello.txt"})),
            (
                "write",
                json!({"path": "created.txt", "content": "hello remote\nline 2\n"}),
            ),
        ],
        vec![
            (
                "edit",
                json!({"path": "created.txt", "oldText": "line 2", "newText": "line two"}),
            ),
            ("glob", json!({"pattern": "*.txt"})),
        ],
        vec![
            ("grep", json!({"pattern": "line two"})),
            ("exec", json!({"command": "pwd && cat created.txt"})),
            ("read", json!({"path": "secret.txt", "env": "local"})),
            ("exec", json!({"command": "echo nope", "env": "local"})),
        ],
        vec![],
    ]);

    let server = launch_server(&home, model.clone(), false).await;
    let (remote_view, remote_task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": ["worker-a"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let env_state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(env_state["result"]["defaultEnv"], "worker-a", "{env_state}");
    assert_eq!(env_state["result"]["envs"].as_array().unwrap().len(), 1);
    assert_eq!(env_state["result"]["envs"][0]["target"], "worker-a");
    assert_eq!(env_state["result"]["envs"][0]["online"], true);

    run_turn(&mut client, &session_id, "work on worker-a").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 8, "{results:?}");

    assert!(
        !results[0].1 && results[0].2.contains("worker-a-v1"),
        "{:?}",
        results[0]
    );
    assert!(!results[1].1, "{:?}", results[1]);
    for (index, operation) in [(1, "add"), (2, "modify")] {
        let change = &results[index].3.as_ref().unwrap()["fileChange"];
        assert_eq!(change["path"], json!(home.worker_a().join("created.txt")));
        assert_eq!(change["operation"], operation);
        assert!(change["hunks"].is_string());
    }
    {
        use dim_agent_types::{MessageContent, MessagePart};
        let captured = requests.lock().unwrap();
        let messages = &captured.last().unwrap().messages;
        for result in &results[1..=2] {
            assert!(messages.iter().any(|message| {
                matches!(&message.content, MessageContent::Parts(parts)
                    if parts.iter().any(|part| matches!(part, MessagePart::ToolResult {
                        content: ToolContent::Text(text), structured_content: None, ..
                    } if text == &result.2)))
            }));
        }
    }
    assert!(!home.local_dir().join("created.txt").exists());
    assert_eq!(
        std::fs::read_to_string(home.worker_a().join("created.txt")).unwrap(),
        "hello remote\nline two\n"
    );
    assert!(!results[2].1, "{:?}", results[2]);
    assert!(
        !results[3].1 && results[3].2.contains("hello.txt") && results[3].2.contains("created.txt"),
        "{:?}",
        results[3]
    );
    assert!(
        !results[4].1 && results[4].2.contains("line two"),
        "{:?}",
        results[4]
    );
    assert!(
        !results[5].1
            && results[5].2.contains(home.worker_a().to_str().unwrap())
            && results[5].2.contains("line two"),
        "{:?}",
        results[5]
    );
    assert!(
        results[6].1
            && results[6].2.contains("not allowed")
            && results[6]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed")
            && !results[6].2.contains("TOP_SECRET_LOCAL"),
        "{:?}",
        results[6]
    );
    assert!(
        results[7].1
            && results[7].2.contains("not allowed")
            && results[7]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed"),
        "{:?}",
        results[7]
    );

    let request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&*captured[0]).unwrap()
    };
    assert!(
        request_json.contains("<execution_environments default=\\\"worker-a\\\">"),
        "{request_json}"
    );
    assert!(
        request_json.contains("REMOTE_A_INSTRUCTION"),
        "{request_json}"
    );
    assert!(
        !request_json.contains("LOCAL_SECRET_INSTRUCTION"),
        "{request_json}"
    );

    let disposed = remote_view.dispose();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, disposed).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, remote_task).await;

    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-a").unwrap())
        .is_empty()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "worker-a services did not unmount"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    model.push_turn(vec![
        vec![
            ("read", json!({"path": "hello.txt"})),
            ("exec", json!({"command": "echo should-not-run-locally"})),
        ],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "try after disconnect").await;

    let all_events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let all_results = tool_results(&all_events);
    assert_eq!(all_results.len(), 10, "{all_results:?}");
    assert!(
        all_results[8].1
            && all_results[8].2.contains("offline")
            && all_results[8]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_offline"),
        "{:?}",
        all_results[8]
    );
    assert!(
        all_results[9].1
            && all_results[9].2.contains("offline")
            && all_results[9]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_offline"),
        "{:?}",
        all_results[9]
    );
    assert!(all_events.iter().any(|event| matches!(
        &event.kind,
        EventKind::TurnEnd(data) if matches!(data.outcome, TurnOutcome::Completed { .. })
    )));

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_env_session_switches_persists_and_routes_shell_mode() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("who.txt"), "i-am-local").unwrap();
    std::fs::write(home.worker_a().join("who.txt"), "i-am-worker-a").unwrap();
    std::fs::write(home.worker_b().join("who.txt"), "i-am-worker-b").unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![
            ("read", json!({"path": "who.txt"})),
            ("read", json!({"path": "who.txt", "env": "local"})),
            ("read", json!({"path": "who.txt", "env": "worker-b"})),
        ],
        vec![],
    ]);

    let server = launch_server(&home, model.clone(), true).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let (view_b, task_b) = mount_remote(&server, "worker-b", &home.worker_b()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let attach_b = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-b",
                "makeDefault": true
            }),
        )
        .await;
    assert!(attach_b.get("error").is_none(), "{attach_b}");
    assert_eq!(attach_b["result"]["defaultEnv"], "worker-b");
    assert_eq!(attach_b["result"]["envs"].as_array().unwrap().len(), 3);

    let notice = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["defaultEnv"] == "worker-b"
        })
        .await;
    assert_eq!(notice["params"]["sessionId"], session_id);

    let set_local = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": session_id, "target": "local"}),
        )
        .await;
    assert!(set_local.get("error").is_none(), "{set_local}");
    assert_eq!(set_local["result"]["defaultEnv"], "local");

    let detach_b = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-b"}),
        )
        .await;
    assert!(detach_b.get("error").is_none(), "{detach_b}");
    assert_eq!(detach_b["result"]["envs"].as_array().unwrap().len(), 2);

    let detach_a = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detach_a.get("error").is_none(), "{detach_a}");
    let detach_last = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "local"}),
        )
        .await;
    assert_eq!(
        detach_last["error"]["data"]["appError"], "env_last_remaining",
        "{detach_last}"
    );

    let reattach_a = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "makeDefault": true
            }),
        )
        .await;
    assert!(reattach_a.get("error").is_none(), "{reattach_a}");

    let _ = client
        .rpc("session.detach", json!({"sessionId": session_id}))
        .await;
    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_b.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_b).await;
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_server(&home, model.clone(), true).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let (view_b, task_b) = mount_remote(&server, "worker-b", &home.worker_b()).await;
    let mut client = Client::connect(&server).await;

    let reloaded = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(reloaded.get("error").is_none(), "{reloaded}");
    assert_eq!(reloaded["result"]["defaultEnv"], "worker-a", "{reloaded}");
    let targets: Vec<&str> = reloaded["result"]["envs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["target"].as_str().unwrap())
        .collect();
    assert_eq!(targets, vec!["local", "worker-a"]);

    run_turn(&mut client, &session_id, "read from multiple envs").await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(
        !results[0].1 && results[0].2.contains("i-am-worker-a"),
        "{:?}",
        results[0]
    );
    assert!(
        !results[1].1 && results[1].2.contains("i-am-local"),
        "{:?}",
        results[1]
    );
    assert!(
        results[2].1
            && results[2].2.contains("not allowed")
            && results[2]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed"),
        "{:?}",
        results[2]
    );

    model.push_turn(vec![
        vec![
            ("execute", json!({"command": "cat who.txt"})),
            ("execute", json!({"command": "cat who.txt", "env": "local"})),
        ],
        vec![],
    ]);
    let shell_session = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "toolMode": "shell",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let shell_sid = shell_session["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{shell_session}"))
        .to_owned();
    run_turn(&mut client, &shell_sid, "run shell commands").await;
    let shell_events = chain_events(&live_session(&server, &shell_sid), "main", ..)
        .await
        .unwrap();
    let shell_results = tool_results(&shell_events);
    assert_eq!(shell_results.len(), 2, "{shell_results:?}");
    assert!(
        !shell_results[0].1 && shell_results[0].2.contains("i-am-worker-a"),
        "{:?}",
        shell_results[0]
    );
    assert!(
        !shell_results[1].1 && shell_results[1].2.contains("i-am-local"),
        "{:?}",
        shell_results[1]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_b.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_b).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prompt_reloads_instructions_shell_persists_remotely_and_corrupt_env_fails_closed() {
    let home = Home::new();
    let local_dir_2 = home.0.join("local-workspace-2");
    std::fs::create_dir_all(&local_dir_2).unwrap();
    let local_dir_2 = local_dir_2.canonicalize().unwrap();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_ONLY_INSTR_99").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_ONLY_INSTR_77").unwrap();
    std::fs::write(local_dir_2.join("marker2.txt"), "second-local-dir").unwrap();

    let (model, requests) = CapturingScriptedModel::new(vec![vec![]]);
    let server = launch_server(&home, model.clone(), true).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "local",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let sid = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    run_turn(&mut client, &sid, "turn 1 on local").await;
    let turn1_msg_count = {
        let captured = requests.lock().unwrap();
        let req0 = serde_json::to_string(&captured[0]).unwrap();
        assert!(req0.contains("LOCAL_ONLY_INSTR_99"), "{req0}");
        captured[0].messages.len()
    };

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": sid, "target": "local"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");

    model.push_turn(vec![vec![]]);
    run_turn(&mut client, &sid, "turn 2 immediately after dropping local").await;
    {
        let captured = requests.lock().unwrap();
        let delta = serde_json::to_string(&captured[1].messages[turn1_msg_count..]).unwrap();
        assert!(
            delta.contains("op=\\\"replace\\\"") && delta.contains("REMOTE_ONLY_INSTR_77"),
            "{delta}"
        );
        assert!(!delta.contains("LOCAL_ONLY_INSTR_99"), "{delta}");
    }

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-a").unwrap())
        .is_empty()
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let created_offline = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    {"target": "local"},
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "local",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let offline_sid = created_offline["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created_offline}"))
        .to_owned();
    let detached_offline = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": offline_sid, "target": "local"}),
        )
        .await;
    assert!(
        detached_offline.get("error").is_none(),
        "{detached_offline}"
    );

    model.push_turn(vec![vec![]]);
    run_turn(&mut client, &offline_sid, "turn 1 with remote offline").await;
    {
        let captured = requests.lock().unwrap();
        let req2 = serde_json::to_string(&captured[2]).unwrap();
        assert!(
            req2.contains("dim/instructions/project") && req2.contains("op=\\\"revoke\\\""),
            "detaching local while remote is offline must revoke project instructions: {req2}"
        );
    }

    let (view_a2, task_a2) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    model.push_turn(vec![
        vec![(
            "execute",
            json!({"command": "export DIM_PERSIST_VAR=alive_42"}),
        )],
        vec![(
            "execute",
            json!({"command": "printf '%s' \"$DIM_PERSIST_VAR\""}),
        )],
        vec![(
            "execute",
            json!({"command": "sleep 0.2; echo bg-done", "runInBackground": true}),
        )],
        vec![("execute", json!({"command": "pwd", "env": "local"}))],
        vec![],
    ]);
    let shell_created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "toolMode": "shell",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let shell_sid = shell_created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{shell_created}"))
        .to_owned();
    run_turn(&mut client, &shell_sid, "remote persistent shell and bg").await;
    let shell_events = chain_events(&live_session(&server, &shell_sid), "main", ..)
        .await
        .unwrap();
    let shell_results = tool_results(&shell_events);
    assert_eq!(shell_results.len(), 4, "{shell_results:?}");
    assert!(!shell_results[0].1, "{:?}", shell_results[0]);
    assert!(
        !shell_results[1].1 && shell_results[1].2.contains("alive_42"),
        "remote shell must preserve env across commands: {:?}",
        shell_results[1]
    );
    assert!(
        !shell_results[2].1
            && shell_results[2]
                .3
                .as_ref()
                .is_some_and(|s| s["type"] == "started" && s["taskId"].is_string()),
        "remote execute must honor runInBackground: {:?}",
        shell_results[2]
    );
    assert!(
        !shell_results[3].1
            && shell_results[3]
                .2
                .contains(home.local_dir().to_str().unwrap()),
        "{:?}",
        shell_results[3]
    );

    let detach_local = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": shell_sid, "target": "local"}),
        )
        .await;
    assert!(detach_local.get("error").is_none(), "{detach_local}");
    let reattach_local = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": shell_sid, "target": "local", "cwd": local_dir_2}),
        )
        .await;
    assert!(reattach_local.get("error").is_none(), "{reattach_local}");

    model.push_turn(vec![
        vec![("execute", json!({"command": "pwd", "env": "local"}))],
        vec![],
    ]);
    run_turn(&mut client, &shell_sid, "local shell after cwd change").await;
    let after_reattach = chain_events(&live_session(&server, &shell_sid), "main", ..)
        .await
        .unwrap();
    let after_results = tool_results(&after_reattach);
    let last_pwd = after_results.last().unwrap();
    assert!(
        !last_pwd.1 && last_pwd.2.contains(local_dir_2.to_str().unwrap()),
        "local shell must switch to reattached cwd: {last_pwd:?}"
    );

    let read_before = client
        .rpc(
            "settings.read",
            json!({"source": "sandbox", "scope": "user"}),
        )
        .await;
    assert!(read_before.get("error").is_none(), "{read_before}");
    let rev0 = read_before["result"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let updated_sandbox = client
        .rpc(
            "settings.update",
            json!({
                "source": "sandbox",
                "scope": "user",
                "expectedRevision": rev0,
                "document": {
                    "e2b": {
                        "apiUrl": "https://sandbox.example/e2b/api",
                        "apiKey": "write-only-secret-token",
                        "template": "base"
                    }
                }
            }),
        )
        .await;
    assert!(updated_sandbox.get("error").is_none(), "{updated_sandbox}");
    assert!(
        updated_sandbox["result"]["document"]["e2b"]
            .get("apiKey")
            .is_none(),
        "settings.update must omit apiKey: {updated_sandbox}"
    );
    assert_eq!(
        updated_sandbox["result"]["writeOnlySet"],
        json!(["/e2b/apiKey"])
    );
    let read_redacted = client
        .rpc(
            "settings.read",
            json!({"source": "sandbox", "scope": "user"}),
        )
        .await;
    assert!(
        read_redacted["result"]["document"]["e2b"]
            .get("apiKey")
            .is_none(),
        "settings.read must omit apiKey: {read_redacted}"
    );
    assert_eq!(
        read_redacted["result"]["writeOnlySet"],
        json!(["/e2b/apiKey"])
    );
    let rev1 = read_redacted["result"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let updated_template = client
        .rpc(
            "settings.update",
            json!({
                "source": "sandbox",
                "scope": "user",
                "expectedRevision": rev1,
                "document": {
                    "e2b": {
                        "apiUrl": "https://sandbox.example/e2b/api",
                        "template": "custom-tpl"
                    }
                }
            }),
        )
        .await;
    assert!(
        updated_template.get("error").is_none(),
        "{updated_template}"
    );
    assert_eq!(
        updated_template["result"]["writeOnlySet"],
        json!(["/e2b/apiKey"]),
        "omitting apiKey must preserve existing key"
    );
    let rev2 = updated_template["result"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let cleared = client
        .rpc(
            "settings.update",
            json!({
                "source": "sandbox",
                "scope": "user",
                "expectedRevision": rev2,
                "document": {
                    "e2b": {
                        "apiUrl": "https://sandbox.example/e2b/api",
                        "apiKey": null,
                        "template": "custom-tpl"
                    }
                }
            }),
        )
        .await;
    assert!(cleared.get("error").is_none(), "{cleared}");
    assert!(
        cleared["result"].get("writeOnlySet").is_none(),
        "explicit null must clear stored apiKey: {cleared}"
    );

    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a2.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a2).await;
    server.shutdown();
    server.join().await.unwrap();

    let db = rusqlite::Connection::open(home.0.join("native").join("dimcode.sqlite")).unwrap();
    let updated_rows = db
        .execute(
            "UPDATE agent_sessions SET config = json_set(config, '$.environments', json('{\"envs\":{},\"defaultEnv\":\"local\"}')) WHERE session_id = ?1",
            [&sid],
        )
        .unwrap();
    assert_eq!(updated_rows, 1);
    drop(db);

    model.push_turn(vec![vec![("read", json!({"path": "AGENTS.md"}))], vec![]]);
    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;

    let search = client
        .rpc(
            "session.files.search",
            json!({"sessionId": sid, "query": "AGENTS"}),
        )
        .await;
    assert!(
        search.get("error").is_some(),
        "corrupt persisted environments must fail closed on completion: {search}"
    );
    run_turn(&mut client, &sid, "read with corrupt env").await;
    let corrupt_events = chain_events(&live_session(&server, &sid), "main", ..)
        .await
        .unwrap();
    let corrupt_results = tool_results(&corrupt_events);
    let last_corrupt = corrupt_results.last().unwrap();
    assert!(
        last_corrupt.1 && !last_corrupt.2.contains("LOCAL_ONLY_INSTR_99"),
        "corrupt persisted environments must fail closed on tool calls: {last_corrupt:?}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_file_permission_facts_enforce_symlinks_system_paths_and_offline() {
    let home = Home::new();
    let outside_dir = home.0.join("outside");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_secret = outside_dir.join("secret.txt");
    std::fs::write(&outside_secret, "TOP_SECRET_OUTSIDE").unwrap();
    let outside_escape = outside_dir.join("escaped.txt");
    std::os::unix::fs::symlink(&outside_dir, home.worker_a().join("escape_dir")).unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "write",
            json!({"path": "local_ok.txt", "content": "in-local-workspace", "env": "local"}),
        )],
        vec![(
            "write",
            json!({"path": "escape_dir/escaped.txt", "content": "after-approval"}),
        )],
        vec![("read", json!({"path": outside_secret.to_str().unwrap()}))],
        vec![(
            "write",
            json!({"path": "/etc/dim-never-written-test", "content": "nope"}),
        )],
        vec![],
    ]);

    let server = launch_server(&home, model.clone(), false).await;
    let (view_a, task_a) = mount_remote_with_roots(
        &server,
        "worker-a",
        vec![home.0.clone(), PathBuf::from("/etc")],
    )
    .await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    {"target": "local"},
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "test remote facts"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");

    let escape_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(escape_approval["params"]["call"]["name"], "write");
    assert_eq!(
        escape_approval["params"]["call"]["input"]["env"], "worker-a",
        "{escape_approval}"
    );
    assert!(
        escape_approval["params"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("escaped.txt"),
        "{escape_approval}"
    );
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": escape_approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");

    let read_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(read_approval["params"]["call"]["name"], "read");
    assert_eq!(
        read_approval["params"]["call"]["input"]["env"], "worker-a",
        "{read_approval}"
    );
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": read_approval["params"]["requestId"],
                "decision": "deny"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");

    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "system path write and local workspace write must not prompt: {:?}",
        client.notices
    );
    assert_eq!(
        std::fs::read_to_string(home.local_dir().join("local_ok.txt")).unwrap(),
        "in-local-workspace"
    );
    assert_eq!(
        std::fs::read_to_string(&outside_escape).unwrap(),
        "after-approval"
    );

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(!results[0].1, "{:?}", results[0]);
    assert!(!results[1].1, "{:?}", results[1]);
    assert!(
        results[2].1 && !results[2].2.contains("TOP_SECRET_OUTSIDE"),
        "{:?}",
        results[2]
    );
    assert!(
        results[3].1 && results[3].2.contains("system path"),
        "{:?}",
        results[3]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-a").unwrap())
        .is_empty()
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    model.push_turn(vec![
        vec![("exec", json!({"command": "echo offline"}))],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "exec while offline").await;

    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "offline remote exec must reject with env_offline without prompting: {:?}",
        client.notices
    );
    let all_events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let all_results = tool_results(&all_events);
    assert_eq!(all_results.len(), 5, "{all_results:?}");
    assert!(
        all_results[4].1
            && all_results[4]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_offline"),
        "{:?}",
        all_results[4]
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_locks_target_across_default_switch_and_rejects_remount_or_detach() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("who.txt"), "local-only").unwrap();
    std::fs::write(home.worker_a().join("who.txt"), "worker-a-gen1").unwrap();
    std::fs::write(home.worker_b().join("who.txt"), "worker-a-gen2").unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "cat who.txt"}))],
        vec![],
    ]);

    let server = launch_server(&home, model.clone(), false).await;
    let (view_a1, task_a1) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "implicit target"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");

    let first_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(first_approval["params"]["call"]["input"]["env"], "worker-a");
    let first_id = first_approval["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();

    let switched = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": session_id, "target": "local"}),
        )
        .await;
    assert!(switched.get("error").is_none(), "{switched}");

    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": first_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(
        !results[0].1 && results[0].2.contains("worker-a-gen1"),
        "switching defaultEnv while pending must not redirect approved call: {:?}",
        results[0]
    );

    let switched_back = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(switched_back.get("error").is_none(), "{switched_back}");

    model.push_turn(vec![
        vec![("exec", json!({"command": "cat who.txt"}))],
        vec![],
    ]);
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "remount pending"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let second_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let second_id = second_approval["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a1.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a1).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-a").unwrap())
        .is_empty()
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (view_a2, task_a2) = mount_remote(&server, "worker-a", &home.worker_b()).await;

    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": second_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        results[1].1
            && results[1].2.contains("replaced while approval was pending")
            && !results[1].2.contains("worker-a-gen2"),
        "remounted same-name target must reject stale approval: {:?}",
        results[1]
    );

    model.push_turn(vec![
        vec![("exec", json!({"command": "echo blank", "env": "   "}))],
        vec![],
    ]);
    client.notices.clear();
    run_turn(&mut client, &session_id, "blank env rejected").await;
    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "blank env must fail closed without prompting: {:?}",
        client.notices
    );
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(
        results[2].1
            && results[2]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed"),
        "blank env must fail with env_not_allowed: {:?}",
        results[2]
    );

    model.push_turn(vec![
        vec![
            (
                "exec",
                json!({"command": "echo first-local", "env": "local"}),
            ),
            ("exec", json!({"command": "cat who.txt", "env": "worker-a"})),
        ],
        vec![],
    ]);
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "queued barrier check"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval_a = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let approval_b = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let (local_id, remote_id) = if approval_a["params"]["call"]["input"]["env"] == "local" {
        (
            approval_a["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned(),
            approval_b["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    } else {
        (
            approval_b["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned(),
            approval_a["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    };
    let allow_queued = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": remote_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(allow_queued.get("error").is_none(), "{allow_queued}");
    tokio::time::sleep(Duration::from_millis(50)).await;

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");

    let allow_first = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": local_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(allow_first.get("error").is_none(), "{allow_first}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 5, "{results:?}");
    assert!(
        !results[3].1 && results[3].2.contains("first-local"),
        "first call executes on local: {:?}",
        results[3]
    );
    assert!(
        results[4].1
            && results[4].2.contains("not allowed")
            && !results[4].2.contains("worker-a-gen2"),
        "queued call waiting on barrier must reject after env detach: {:?}",
        results[4]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a2.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a2).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn local_shell_queue_rejects_cwd_update_and_local_detach() {
    let home = Home::new();
    let workspace_a = home.local_dir();
    let workspace_b = home.0.join("local-b");
    std::fs::create_dir_all(&workspace_b).unwrap();
    std::fs::write(workspace_a.join("marker.txt"), "workspace-a\n").unwrap();
    std::fs::write(workspace_b.join("marker.txt"), "workspace-b\n").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "worker-a\n").unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": workspace_a.to_str().unwrap(),
                "toolMode": "shell",
                "envs": [
                    { "target": "local", "cwd": workspace_a.to_str().unwrap() },
                    { "target": "worker-a", "cwd": home.worker_a().to_str().unwrap() }
                ],
                "defaultEnv": "local",
                "permissionPolicy": { "preset": "workspace-write" }
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let shell = live_session(&server, &session_id)
        .line("main")
        .and_then(|owner| owner.service::<ShellSession>())
        .expect("main branch ShellSession");

    let started1 = workspace_a.join(".started1");
    let gate1 = workspace_a.join(".gate1");
    let ran_in_b = workspace_b.join("ran-in-b");
    let shell_blocker1 = shell.clone();
    let started1_path = started1.clone();
    let gate1_path = gate1.clone();
    let blocker1 = tokio::spawn(async move {
        shell_blocker1
            .run_command(ShellCommandRequest {
                command: format!(
                    "touch '{}' && while [ ! -f '{}' ]; do sleep 0.05; done; echo blocker1",
                    started1_path.display(),
                    gate1_path.display()
                ),
                title: Some("Block queue for cwd update".into()),
                context: CallContext {
                    turn_id: "blocker-turn-1".into(),
                    request_id: "blocker-req-1".into(),
                    call_id: "blocker-call-1".into(),
                },
                timeout_ms: 15_000,
                run_in_background: false,
                env: Some("local".into()),
                expected_cwd: None,
            })
            .await
            .unwrap()
    });
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !started1.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "blocker1 did not start"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    model.push_turn(vec![
        vec![(
            "execute",
            json!({
                "command": format!("cat marker.txt && touch '{}'", ran_in_b.display()),
                "title": "Read marker in workspace A"
            }),
        )],
        vec![],
    ]);
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "queued cwd update"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval1 = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let approval1_id = approval1["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let allow1 = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": approval1_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(allow1.get("error").is_none(), "{allow1}");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let updated = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "local",
                "cwd": workspace_b.to_str().unwrap(),
                "makeDefault": true
            }),
        )
        .await;
    assert!(updated.get("error").is_none(), "{updated}");

    std::fs::write(&gate1, "go").unwrap();
    let b1 = tokio::time::timeout(WAIT_TIMEOUT, blocker1)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(b1.is_error, Some(true), "{b1:?}");
    let idle1 = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle1.get("error").is_none(), "{idle1}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(
        results[0].1
            && results[0].2.contains("changed after approval")
            && !results[0].2.contains("workspace-b"),
        "queued local execute must fail closed after cwd update: {:?}",
        results[0]
    );
    assert!(
        !ran_in_b.exists(),
        "approved command for workspace A must not execute in workspace B"
    );

    let started2 = workspace_b.join(".started2");
    let gate2 = workspace_b.join(".gate2");
    let ran_detached = workspace_b.join("ran-detached");
    let shell_blocker2 = shell.clone();
    let started2_path = started2.clone();
    let gate2_path = gate2.clone();
    let blocker2 = tokio::spawn(async move {
        shell_blocker2
            .run_command(ShellCommandRequest {
                command: format!(
                    "touch '{}' && while [ ! -f '{}' ]; do sleep 0.05; done; echo blocker2",
                    started2_path.display(),
                    gate2_path.display()
                ),
                title: Some("Block queue for local detach".into()),
                context: CallContext {
                    turn_id: "blocker-turn-2".into(),
                    request_id: "blocker-req-2".into(),
                    call_id: "blocker-call-2".into(),
                },
                timeout_ms: 15_000,
                run_in_background: false,
                env: Some("local".into()),
                expected_cwd: None,
            })
            .await
            .unwrap()
    });
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !started2.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "blocker2 did not start"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    model.push_turn(vec![
        vec![(
            "execute",
            json!({
                "command": format!("cat marker.txt && touch '{}'", ran_detached.display()),
                "title": "Read marker before local detach",
                "env": "local"
            }),
        )],
        vec![],
    ]);
    let submitted2 = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "queued local detach"}),
        )
        .await;
    assert!(submitted2.get("error").is_none(), "{submitted2}");
    let approval2 = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let approval2_id = approval2["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let allow2 = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": approval2_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(allow2.get("error").is_none(), "{allow2}");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "local"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");

    std::fs::write(&gate2, "go").unwrap();
    let b2 = tokio::time::timeout(WAIT_TIMEOUT, blocker2)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(b2.is_error, Some(true), "{b2:?}");
    let idle2 = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle2.get("error").is_none(), "{idle2}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        results[1].1
            && results[1]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed")
            && !results[1].2.contains("workspace-a")
            && !results[1].2.contains("workspace-b"),
        "queued local execute must fail closed after local detach: {:?}",
        results[1]
    );
    assert!(
        !ran_detached.exists(),
        "approved local command must not fall back to session cwd after local detach"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_requests_carry_target_env_and_respect_workspace_write_on_remote() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("who.txt"), "local-file").unwrap();
    std::fs::write(home.worker_a().join("who.txt"), "worker-a-file").unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "write",
            json!({"path": "remote_ok.txt", "content": "written-in-workspace"}),
        )],
        vec![("exec", json!({"command": "cat who.txt"}))],
        vec![("exec", json!({"command": "cat who.txt", "env": "local"}))],
        vec![(
            "exec",
            json!({"command": "echo forbidden", "env": "worker-b"}),
        )],
        vec![],
    ]);

    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "run approvals"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");

    let first_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(first_approval["params"]["call"]["name"], "exec");
    assert_eq!(
        first_approval["params"]["env"], "worker-a",
        "{first_approval}"
    );
    let first_id = first_approval["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": first_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");

    let second_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(second_approval["params"]["call"]["name"], "exec");
    assert_eq!(
        second_approval["params"]["env"], "local",
        "{second_approval}"
    );
    let second_id = second_approval["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": second_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");

    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "disallowed env must not trigger approval: {:?}",
        client.notices
    );

    assert_eq!(
        std::fs::read_to_string(home.worker_a().join("remote_ok.txt")).unwrap(),
        "written-in-workspace"
    );
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let approval_envs: Vec<Option<String>> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ApprovalRequest(data) => Some(data.env.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        approval_envs,
        vec![Some("worker-a".to_owned()), Some("local".to_owned())]
    );
    let results = tool_results(&events);
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(!results[0].1, "{:?}", results[0]);
    assert!(
        !results[1].1 && results[1].2.contains("worker-a-file"),
        "{:?}",
        results[1]
    );
    assert!(
        !results[2].1 && results[2].2.contains("local-file"),
        "{:?}",
        results[2]
    );
    assert!(
        results[3].1
            && results[3].2.contains("not allowed")
            && results[3]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed"),
        "{:?}",
        results[3]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_environment_disconnect_and_reconnect_broadcast_session_notices() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let events_before = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let seq_before = events_before.len();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;

    let offline_notice = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| {
                        envs.iter()
                            .any(|entry| entry["target"] == "worker-a" && entry["online"] == false)
                    })
        })
        .await;
    assert_eq!(offline_notice["params"]["sessionId"], session_id);

    let (view_a2, task_a2) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let online_notice = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| {
                        envs.iter().any(|entry| {
                            entry["target"] == "worker-a"
                                && entry["online"] == true
                                && entry.get("manifest").is_some()
                        })
                    })
        })
        .await;
    assert_eq!(online_notice["params"]["sessionId"], session_id);

    let seq_after = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();
    assert_eq!(
        seq_after, seq_before,
        "live environment online/offline notices must not write Timeline events"
    );

    client.notices.clear();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a2.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a2).await;
    let (view_a3, task_a3) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let rapid_offline = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| {
                        envs.iter()
                            .any(|entry| entry["target"] == "worker-a" && entry["online"] == false)
                    })
        })
        .await;
    assert_eq!(rapid_offline["params"]["sessionId"], session_id);
    let rapid_online = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| {
                        envs.iter()
                            .any(|entry| entry["target"] == "worker-a" && entry["online"] == true)
                    })
        })
        .await;
    assert_eq!(rapid_online["params"]["sessionId"], session_id);

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let _ = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| !envs.iter().any(|entry| entry["target"] == "worker-a"))
        })
        .await;
    client.notices.clear();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a3.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a3).await;
    let (view_a4, task_a4) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !client.notices.iter().any(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
        }),
        "detached target must not trigger availability notices: {:?}",
        client.notices
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a4.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a4).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_describe_does_not_block_detach_and_failed_describe_matches_snapshot() {
    use rutis::host::CtxHost;
    use rutis_bridge::session::{
        Error as BridgeError, HostDispatch, Reply as BridgeReply, Value as BridgeValue, host_key,
    };
    use tokio::sync::Notify;

    struct DummyService;
    impl HostDispatch for DummyService {
        fn methods(&self) -> Option<Value> {
            Some(json!({}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Err(BridgeError::value("unused"))
        }
    }

    struct DropNotify(Arc<Notify>);
    impl Drop for DropNotify {
        fn drop(&mut self) {
            self.0.notify_waiters();
        }
    }

    struct StalledDescribe {
        target: &'static str,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        dropped: Arc<Notify>,
    }
    impl HostDispatch for StalledDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            let target = self.target;
            let entered = self.entered.clone();
            let release = self.release.clone();
            let dropped = self.dropped.clone();
            Ok(BridgeValue::cancellable_future(async move {
                let _guard = DropNotify(dropped);
                entered.notify_waiters();
                release.notified().await;
                Ok(BridgeValue::from(json!({
                    "target": target,
                    "os": "linux",
                    "arch": "x86_64",
                    "home": format!("/srv/{target}"),
                    "roots": [format!("/srv/{target}")],
                    "services": ["fileStorage", "hostPlatform"]
                })))
            }))
        }
    }

    struct StalledEnvPlugin {
        target: &'static str,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        dropped: Arc<Notify>,
    }
    impl rutis::host::DynPlugin for StalledEnvPlugin {
        fn name(&self) -> &str {
            "stalled-env"
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let entered = self.entered.clone();
            let release = self.release.clone();
            let dropped = self.dropped.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fileStorage@{target}")),
                    Arc::new(DummyService),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(DummyService),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(StalledDescribe {
                        target,
                        entered,
                        release,
                        dropped,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    struct RecoverableDescribe {
        target: &'static str,
        fail: Arc<std::sync::atomic::AtomicBool>,
        slow_once: Arc<std::sync::atomic::AtomicBool>,
        slow_entered: Arc<Notify>,
        slow_release: Arc<Notify>,
        describe_calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl HostDispatch for RecoverableDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            let target = self.target;
            self.describe_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let slow = self
                .slow_once
                .swap(false, std::sync::atomic::Ordering::SeqCst);
            let fail = self.fail.clone();
            let slow_entered = self.slow_entered.clone();
            let slow_release = self.slow_release.clone();
            Ok(BridgeValue::cancellable_future(async move {
                if slow {
                    slow_entered.notify_waiters();
                    slow_release.notified().await;
                }
                if fail.load(std::sync::atomic::Ordering::SeqCst) {
                    Err(BridgeError::value("describe failed"))
                } else {
                    Ok(BridgeValue::from(json!({
                        "target": target,
                        "os": "linux",
                        "arch": "x86_64",
                        "home": format!("/srv/{target}"),
                        "roots": [format!("/srv/{target}")],
                        "services": ["fileStorage", "hostPlatform"]
                    })))
                }
            }))
        }
    }

    struct RecoverableEnvPlugin {
        target: &'static str,
        fail: Arc<std::sync::atomic::AtomicBool>,
        slow_once: Arc<std::sync::atomic::AtomicBool>,
        slow_entered: Arc<Notify>,
        slow_release: Arc<Notify>,
        describe_calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl rutis::host::DynPlugin for RecoverableEnvPlugin {
        fn name(&self) -> &str {
            "recoverable-env"
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let fail = self.fail.clone();
            let slow_once = self.slow_once.clone();
            let slow_entered = self.slow_entered.clone();
            let slow_release = self.slow_release.clone();
            let describe_calls = self.describe_calls.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fileStorage@{target}")),
                    Arc::new(DummyService),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(DummyService),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(RecoverableDescribe {
                        target,
                        fail,
                        slow_once,
                        slow_entered,
                        slow_release,
                        describe_calls,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    fn notice_target_online(msg: &Value, target: &str) -> Option<bool> {
        if msg["method"] != "session.notice"
            || msg["params"]["source"] != "SessionEnvironments"
            || msg["params"]["kind"] != "environments"
        {
            return None;
        }
        msg["params"]["data"]["envs"]
            .as_array()?
            .iter()
            .find(|entry| entry["target"] == target)?["online"]
            .as_bool()
    }

    fn reply_target_online(reply: &Value, target: &str) -> bool {
        reply["result"]["envs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["target"] == target)
            .unwrap()["online"]
            .as_bool()
            .unwrap()
    }

    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    {"target": "local"},
                    {"target": "stalled", "cwd": "/srv/stalled"},
                    {"target": "beta", "cwd": home.worker_b()},
                    {"target": "failing", "cwd": "/srv/failing"},
                    {"target": "parked", "cwd": "/srv/parked"}
                ],
                "defaultEnv": "local"
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let mut client_y = Client::connect(&server).await;
    let attached_y = client_y
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached_y.get("error").is_none(), "{attached_y}");
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let events_before = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();

    let root = server.root();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let entered_wait = entered.notified();
    tokio::pin!(entered_wait);
    entered_wait.as_mut().enable();
    let dropped_wait = dropped.notified();
    tokio::pin!(dropped_wait);
    dropped_wait.as_mut().enable();
    let stalled_plugin = root.plugin(StalledEnvPlugin {
        target: "stalled",
        entered: entered.clone(),
        release: release.clone(),
        dropped: dropped.clone(),
    });
    wait_fiber_active(&stalled_plugin).await;
    tokio::time::timeout(WAIT_TIMEOUT, entered_wait)
        .await
        .expect("registry entered stalled describe");

    client.notices.clear();
    let (beta_view_1, beta_task_1) = mount_remote(&server, "beta", &home.worker_b()).await;
    let beta_online_notice = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(true))
        .await;
    assert_eq!(
        notice_target_online(&beta_online_notice, "stalled"),
        Some(false),
        "stalled target must not report online while describe is pending: {beta_online_notice}"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_1.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_1).await;
    let beta_offline_notice = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(false))
        .await;
    assert_eq!(
        notice_target_online(&beta_offline_notice, "stalled"),
        Some(false),
        "beta offline must arrive while stalled describe remains pending: {beta_offline_notice}"
    );

    let events_after_beta = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();
    assert_eq!(
        events_before, events_after_beta,
        "availability transitions while stalled must not write to Timeline"
    );

    let detach_start = tokio::time::Instant::now();
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "stalled"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    assert!(
        detach_start.elapsed() < Duration::from_secs(1),
        "detach must not block on stalled describe: {:?}",
        detach_start.elapsed()
    );
    client.notices.clear();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, stalled_plugin.dispose()).await;
    tokio::time::timeout(Duration::from_secs(2), dropped_wait)
        .await
        .expect("unmounting stalled target must interrupt its pending describe");
    release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !client.notices.iter().any(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| envs.iter().any(|entry| entry["target"] == "stalled"))
        }),
        "detached target must not reappear after stalled describe settles: {:?}",
        client.notices
    );

    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    let events_after_detach = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();

    let (beta_view_2, beta_task_2) = mount_remote(&server, "beta", &home.worker_b()).await;
    let _ = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(true))
        .await;
    client.notices.clear();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_2.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_2).await;
    let (beta_view_3, beta_task_3) = mount_remote(&server, "beta", &home.worker_b()).await;
    let flip1 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    let flip2 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    assert_eq!(
        (
            notice_target_online(&flip1, "beta"),
            notice_target_online(&flip2, "beta")
        ),
        (Some(false), Some(true)),
        "rapid offline then online flips must arrive in order: flip1={flip1}, flip2={flip2}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_3.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_3).await;
    let beta_off_3 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    assert_eq!(notice_target_online(&beta_off_3, "beta"), Some(false));

    client.notices.clear();
    let (beta_view_4, beta_task_4) = mount_remote(&server, "beta", &home.worker_b()).await;
    let beta_on_4 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_4.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_4).await;
    let beta_off_4 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    assert_eq!(
        (
            notice_target_online(&beta_on_4, "beta"),
            notice_target_online(&beta_off_4, "beta")
        ),
        (Some(true), Some(false)),
        "ready online then offline must emit [true, false] in order"
    );

    let envs_registry = root
        .get::<dim_app_server::environment::ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");
    let failing_target = MountTarget::remote("failing").unwrap();
    let parked_target = MountTarget::remote("parked").unwrap();

    client.notices.clear();
    let fail_describe = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let slow_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slow_entered = Arc::new(Notify::new());
    let slow_release = Arc::new(Notify::new());
    let describe_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let failing_plugin = root.plugin(RecoverableEnvPlugin {
        target: "failing",
        fail: fail_describe.clone(),
        slow_once: slow_once.clone(),
        slow_entered: slow_entered.clone(),
        slow_release: slow_release.clone(),
        describe_calls: describe_calls.clone(),
    });
    wait_fiber_active(&failing_plugin).await;
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !envs_registry.is_unhealthy(&failing_target) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("failing target reaches Unhealthy after initial describe error");
    let snapshot = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !reply_target_online(&snapshot, "failing"),
        "failed describe must stay offline in snapshot: {snapshot}"
    );
    assert!(
        !client
            .notices
            .iter()
            .any(|msg| notice_target_online(msg, "failing").is_some()),
        "failed initial describe must not emit online or offline notice: {:?}",
        client.notices
    );

    fail_describe.store(false, std::sync::atomic::Ordering::SeqCst);
    let recovered = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        reply_target_online(&recovered, "failing"),
        "recovered describe must report online: {recovered}"
    );
    let recovered_notice = client
        .next_notice(|msg| notice_target_online(msg, "failing") == Some(true))
        .await;
    assert_eq!(
        notice_target_online(&recovered_notice, "failing"),
        Some(true)
    );

    client.notices.clear();
    let (beta_view_5, beta_task_5) = mount_remote(&server, "beta", &home.worker_b()).await;
    let beta_on_5 = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(true))
        .await;
    assert_eq!(
        notice_target_online(&beta_on_5, "failing"),
        Some(true),
        "unrelated online notice must preserve Ready target readiness: {beta_on_5}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_5.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_5).await;
    let beta_off_5 = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(false))
        .await;
    assert_eq!(
        notice_target_online(&beta_off_5, "failing"),
        Some(true),
        "unrelated offline notice must preserve Ready target readiness: {beta_off_5}"
    );

    let calls_before_cached_reads = describe_calls.load(std::sync::atomic::Ordering::SeqCst);
    fail_describe.store(true, std::sync::atomic::Ordering::SeqCst);
    let cached_y = client_y
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        reply_target_online(&cached_y, "failing"),
        "Ready mount generation must reuse cached manifest without re-probing: {cached_y}"
    );
    assert_eq!(
        describe_calls.load(std::sync::atomic::Ordering::SeqCst),
        calls_before_cached_reads,
        "session.env.get must not invoke describe again for an already Ready target"
    );

    client.notices.clear();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, failing_plugin.dispose()).await;
    let failing_offline = client
        .next_notice(|msg| notice_target_online(msg, "failing") == Some(false))
        .await;
    assert_eq!(
        notice_target_online(&failing_offline, "failing"),
        Some(false),
        "unmounting Ready target must deliver offline notice"
    );

    client.notices.clear();
    let control_entered = Arc::new(Notify::new());
    let control_release = Arc::new(Notify::new());
    let control_dropped = Arc::new(Notify::new());
    let control_wait = control_entered.notified();
    tokio::pin!(control_wait);
    control_wait.as_mut().enable();
    let dropped_wait = control_dropped.notified();
    tokio::pin!(dropped_wait);
    dropped_wait.as_mut().enable();
    let failing_plugin_control = root.plugin(StalledEnvPlugin {
        target: "failing",
        entered: control_entered.clone(),
        release: control_release.clone(),
        dropped: control_dropped.clone(),
    });
    wait_fiber_active(&failing_plugin_control).await;
    tokio::time::timeout(WAIT_TIMEOUT, control_wait)
        .await
        .expect("control probe entered pending describe");
    let while_probing = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !reply_target_online(&while_probing, "failing"),
        "Probing target must report offline until Ready: {while_probing}"
    );
    tokio::time::timeout(WAIT_TIMEOUT, failing_plugin_control.dispose())
        .await
        .expect("control plugin disposal timed out")
        .unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, dropped_wait)
        .await
        .expect("unmounting the Probing target must cancel its pending describe");
    control_release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !client
            .notices
            .iter()
            .any(|msg| notice_target_online(msg, "failing").is_some()),
        "unready Probing target unmounted before Ready must stay suppressed: {:?}",
        client.notices
    );

    let parked_fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let parked_slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let parked_entered = Arc::new(Notify::new());
    let parked_release = Arc::new(Notify::new());
    let parked_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let parked_plugin = root.plugin(RecoverableEnvPlugin {
        target: "parked",
        fail: parked_fail.clone(),
        slow_once: parked_slow.clone(),
        slow_entered: parked_entered.clone(),
        slow_release: parked_release.clone(),
        describe_calls: parked_calls.clone(),
    });
    wait_fiber_active(&parked_plugin).await;
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !envs_registry.is_unhealthy(&parked_target) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("parked target reaches Unhealthy");

    client.notices.clear();
    fail_describe.store(false, std::sync::atomic::Ordering::SeqCst);
    let pending_wait = slow_entered.notified();
    tokio::pin!(pending_wait);
    pending_wait.as_mut().enable();
    slow_once.store(true, std::sync::atomic::Ordering::SeqCst);
    let failing_plugin_pending = root.plugin(RecoverableEnvPlugin {
        target: "failing",
        fail: fail_describe.clone(),
        slow_once: slow_once.clone(),
        slow_entered: slow_entered.clone(),
        slow_release: slow_release.clone(),
        describe_calls: describe_calls.clone(),
    });
    wait_fiber_active(&failing_plugin_pending).await;
    tokio::time::timeout(WAIT_TIMEOUT, pending_wait)
        .await
        .expect("pending probe entered describe");

    let parked_get_wait = parked_entered.notified();
    tokio::pin!(parked_get_wait);
    parked_get_wait.as_mut().enable();
    parked_fail.store(false, std::sync::atomic::Ordering::SeqCst);
    parked_slow.store(true, std::sync::atomic::Ordering::SeqCst);
    let sid_y = session_id.clone();
    let parked_get = tokio::spawn(async move {
        let reply = client_y
            .rpc("session.env.get", json!({"sessionId": sid_y}))
            .await;
        (client_y, reply)
    });
    tokio::time::timeout(WAIT_TIMEOUT, parked_get_wait)
        .await
        .expect("client_y get parked on parked target refresh");

    slow_release.notify_one();
    let ready_while_parked = client
        .next_notice(|msg| notice_target_online(msg, "failing") == Some(true))
        .await;
    assert_eq!(
        notice_target_online(&ready_while_parked, "failing"),
        Some(true)
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, failing_plugin_pending.dispose()).await;
    let offline_while_parked = client
        .next_notice(|msg| notice_target_online(msg, "failing") == Some(false))
        .await;
    assert_eq!(
        notice_target_online(&offline_while_parked, "failing"),
        Some(false),
        "disconnect during parked get must emit offline notice exactly once"
    );

    parked_release.notify_one();
    let (mut client_y, parked_reply) = tokio::time::timeout(WAIT_TIMEOUT, parked_get)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !reply_target_online(&parked_reply, "failing"),
        "parked get resuming after disconnect must never paint disconnected target online: {parked_reply}"
    );
    assert!(
        reply_target_online(&parked_reply, "parked"),
        "parked target recovered during get: {parked_reply}"
    );
    let _ = client_y
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !client
            .notices
            .iter()
            .any(|msg| notice_target_online(msg, "failing") == Some(false)),
        "disconnect must reach client exactly once: {:?}",
        client.notices
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, parked_plugin.dispose()).await;

    let events_after = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();
    assert_eq!(
        events_after_detach, events_after,
        "availability notices must not write to Timeline"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_tool_outputs_offload_attribute_page_and_enforce_owned_permissions() {
    let home = Home::new();
    let remote_a_home = home.0.join("remote-a-home");
    let remote_a_work = remote_a_home.join("work");
    std::fs::create_dir_all(&remote_a_work).unwrap();
    let padding = "x".repeat(980);
    let mut huge = String::with_capacity(18_000 * 1024);
    for line in 1..=18_000 {
        huge.push_str(&format!("remote-huge-line-{line:04}-{padding}\n"));
    }
    assert!(
        huge.len() as u64 > dim_agent_capabilities::file_storage::MAX_STAGED_SESSION_FILE_BYTES
    );
    std::fs::write(remote_a_work.join("huge.txt"), &huge).unwrap();

    let (model, requests) =
        CapturingScriptedModel::new(vec![vec![("read", json!({"path": "huge.txt"}))], vec![]]);
    let server = launch_server(&home, model.clone(), false).await;
    let (view_a, task_a) = mount_remote_with_home(
        &server,
        "worker-a",
        vec![remote_a_work.clone()],
        remote_a_home.clone(),
    )
    .await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": ["worker-a"],
                "permissionPolicy": {
                    "preset": "workspace-write",
                    "allowedTools": ["exec"]
                }
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    run_turn(&mut client, &session_id, "read huge remote file").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(!results[0].1, "{:?}", results[0]);
    assert!(
        results[0].2.contains("Env: worker-a") && results[0].2.contains("Full output:"),
        "{:?}",
        results[0]
    );
    let read_structured = results[0].3.as_ref().expect("read structuredContent");
    assert_eq!(read_structured["env"], "worker-a", "{read_structured}");
    let read_output_path = read_structured["outputPath"]
        .as_str()
        .expect("read offload outputPath")
        .to_owned();
    let expected_remote_files = remote_a_home.join(".dim").join("session-files");
    assert!(
        Path::new(&read_output_path).starts_with(&expected_remote_files),
        "remote read offload must live under worker-a home, got {read_output_path}"
    );
    assert!(
        !home.0.join("outputs").exists()
            || std::fs::read_dir(home.0.join("outputs"))
                .unwrap()
                .next()
                .is_none(),
        "App Server local outputs directory must remain empty for remote read offload"
    );

    model.push_turn(vec![
        vec![
            (
                "read",
                json!({
                    "path": read_output_path,
                    "env": "worker-a",
                    "offset": 1,
                    "limit": 5
                }),
            ),
            (
                "write",
                json!({
                    "path": read_output_path,
                    "env": "worker-a",
                    "content": "tampered"
                }),
            ),
            (
                "exec",
                json!({
                    "command": "sh -c 'i=0; while [ $i -lt 700 ]; do printf \"exec-line-%04d-0123456789abcdef0123456789abcdef\\n\" \"$i\"; i=$((i+1)); done'"
                }),
            ),
        ],
        vec![],
    ]);
    run_turn(
        &mut client,
        &session_id,
        "verify read offload and large exec",
    )
    .await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(
        !results[1].1 && results[1].2.contains("remote-huge-line-0001"),
        "reading remote read-offload must succeed without approval: {:?}",
        results[1]
    );
    assert!(
        results[2].1 && results[2].2.contains("session-owned"),
        "writing to remote read-offload must be denied as session-owned: {:?}",
        results[2]
    );
    assert!(!results[3].1, "{:?}", results[3]);
    assert!(
        results[3].2.contains("Env: worker-a") && results[3].2.contains("Output saved to:"),
        "large remote exec output must carry Env attribution: {:?}",
        results[3]
    );
    let exec_structured = results[3].3.as_ref().expect("exec structuredContent");
    assert_eq!(exec_structured["env"], "worker-a", "{exec_structured}");
    let exec_output_path = exec_structured["outputPath"]
        .as_str()
        .expect("exec outputPath")
        .to_owned();
    let expected_remote_exec = remote_a_home.join(".dim").join("exec");
    assert!(
        Path::new(&exec_output_path).starts_with(&expected_remote_exec),
        "remote exec output must live under worker-a home, got {exec_output_path}"
    );

    model.push_turn(vec![
        vec![
            (
                "read",
                json!({
                    "path": exec_output_path,
                    "env": "worker-a",
                    "offset": 1,
                    "limit": 5
                }),
            ),
            (
                "write",
                json!({
                    "path": exec_output_path,
                    "env": "worker-a",
                    "content": "tampered"
                }),
            ),
            (
                "exec",
                json!({
                    "command": "sleep 0.2 && printf 'bg-line-1\\nbg-line-2\\nbg-line-3\\n'",
                    "runInBackground": true
                }),
            ),
        ],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "verify exec owned and background").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 7, "{results:?}");
    assert!(
        !results[4].1 && results[4].2.contains("exec-line-0000"),
        "reading remote exec output must succeed without approval: {:?}",
        results[4]
    );
    assert!(
        results[5].1 && results[5].2.contains("session-owned"),
        "writing to remote exec output must be denied as session-owned: {:?}",
        results[5]
    );
    assert!(
        !results[6].1 && results[6].2.contains("Env: worker-a"),
        "background remote exec handle must carry Env attribution: {:?}",
        results[6]
    );
    let bg_task_id = results[6]
        .3
        .as_ref()
        .and_then(|fields| fields["taskId"].as_str())
        .expect("background taskId")
        .to_owned();
    assert_eq!(results[6].3.as_ref().unwrap()["env"], "worker-a");

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let current_events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let bg_ended = current_events.iter().any(|event| {
            matches!(
                &event.kind,
                EventKind::ExecEnded(data) if data.task_id == bg_task_id
            )
        });
        let wake_seen = {
            let captured = requests.lock().unwrap();
            captured.iter().any(|req| {
                let serialized = serde_json::to_string(&**req).unwrap();
                serialized.contains("<dim-notification") && serialized.contains(&bg_task_id)
            })
        };
        if bg_ended && wake_seen {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for remote background exec wake"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let started_env = events.iter().find_map(|event| match &event.kind {
        EventKind::ExecStarted(data) if data.task_id == bg_task_id => data.env.clone(),
        _ => None,
    });
    assert_eq!(
        started_env.as_deref(),
        Some("worker-a"),
        "ExecStartedData.env must persist remote target"
    );

    let wake_request_json = {
        let captured = requests.lock().unwrap();
        captured
            .iter()
            .rev()
            .map(|req| serde_json::to_string(&**req).unwrap())
            .find(|text| text.contains("<dim-notification") && text.contains(&bg_task_id))
            .expect("captured wake request")
    };
    assert!(
        wake_request_json.contains("env=\\\"worker-a\\\"")
            && wake_request_json.contains("Env: worker-a")
            && wake_request_json.contains("Output: "),
        "wake notification must attribute env and output path: {wake_request_json}"
    );

    let page = client
        .rpc(
            "session.exec.output.page",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "taskId": bg_task_id,
                "cursor": 0,
                "limit": 4096
            }),
        )
        .await;
    assert!(page.get("error").is_none(), "{page}");
    assert_eq!(
        page["result"]["text"], "bg-line-1\nbg-line-2\nbg-line-3\n",
        "{page}"
    );

    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();

    let (restarted_model, _) = CapturingScriptedModel::new(vec![
        vec![
            (
                "read",
                json!({
                    "path": read_output_path,
                    "env": "worker-a",
                    "offset": 1,
                    "limit": 3
                }),
            ),
            (
                "write",
                json!({
                    "path": read_output_path,
                    "env": "worker-a",
                    "content": "tamper-after-restart"
                }),
            ),
        ],
        vec![],
    ]);
    let server = launch_server(&home, restarted_model, false).await;
    let (view_a, task_a) =
        mount_remote_with_home(&server, "worker-a", vec![remote_a_work], remote_a_home).await;
    let mut client = Client::connect(&server).await;

    run_turn(
        &mut client,
        &session_id,
        "verify owned parity after restart",
    )
    .await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    let tail = &results[results.len() - 2..];
    assert!(
        !tail[0].1 && tail[0].2.contains("remote-huge-line-0001"),
        "manifest-home fallback must allow reading remote session-owned file after restart: {:?}",
        tail[0]
    );
    assert!(
        tail[1].1 && tail[1].2.contains("session-owned"),
        "manifest-home fallback must deny writing remote session-owned file after restart: {:?}",
        tail[1]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_session_files_auto_stage_rewrite_and_never_leak_local_paths() {
    let home = Home::new();
    let remote_a_home = home.0.join("remote-a-home");
    let remote_a_work = remote_a_home.join("work");
    let remote_b_home = home.0.join("remote-b-home");
    let remote_b_work = remote_b_home.join("work");
    std::fs::create_dir_all(&remote_a_work).unwrap();
    std::fs::create_dir_all(&remote_b_work).unwrap();

    let (model, requests) = CapturingScriptedModel::new(vec![vec![]]);
    let server = launch_server(&home, model.clone(), false).await;
    let (view_a, task_a) = mount_remote_with_home(
        &server,
        "worker-a",
        vec![remote_a_work],
        remote_a_home.clone(),
    )
    .await;
    let (view_b, task_b) = mount_remote_with_home(
        &server,
        "worker-b",
        vec![remote_b_work],
        remote_b_home.clone(),
    )
    .await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": ["worker-a"],
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let paste_content = "secret-paste-line-1\nsecret-paste-line-2\n";
    let put_paste = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session_id, "text": paste_content}),
        )
        .await;
    assert!(put_paste.get("error").is_none(), "{put_paste}");
    let paste_id = put_paste["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let paste_local_path = put_paste["result"]["path"].as_str().unwrap().to_owned();

    let binary_payload: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0x00, 0xFF, 0x01, 0x02, 0xFE];
    let session_files = server
        .service::<dim_agent_capabilities::host::SessionFiles>()
        .expect("SessionFiles service");
    let stored_blob =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*session_files)
            .put(
                session_id.clone(),
                "blob.bin".into(),
                binary_payload.clone(),
                CancellationToken::new(),
            )
            .await
            .expect("store binary session file");

    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "user": {
                    "content": [
                        {"type": "text", "text": "inspect attachments"},
                        {
                            "type": "attachment",
                            "fileId": paste_id,
                            "name": "paste.txt",
                            "bytes": paste_content.len(),
                            "text": format!("[Pasted text: {paste_local_path} (2 lines)]")
                        },
                        {
                            "type": "attachment",
                            "fileId": stored_blob.file_id,
                            "name": "blob.bin",
                            "bytes": binary_payload.len(),
                            "text": format!("[Attached file: {}]", stored_blob.path.display())
                        }
                    ]
                }
            }),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let first_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&*captured[0]).unwrap()
    };
    let expected_a_stage_root = remote_a_home
        .join(".dim")
        .join("session-files")
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        first_request_json.contains("env: worker-a")
            && first_request_json.contains(&paste_id)
            && first_request_json.contains(&stored_blob.file_id)
            && first_request_json.contains(&expected_a_stage_root),
        "projected request must stage attachments onto worker-a: {first_request_json}"
    );
    assert!(
        !first_request_json.contains(&paste_local_path)
            && !first_request_json.contains(stored_blob.path.to_str().unwrap()),
        "remote-only session must never leak App Server local paths: {first_request_json}"
    );

    let staged_paste_path = remote_a_home
        .join(".dim")
        .join("session-files")
        .join(&session_id)
        .join(&paste_id)
        .join("paste.txt");
    let staged_blob_path = remote_a_home
        .join(".dim")
        .join("session-files")
        .join(&session_id)
        .join(&stored_blob.file_id)
        .join("blob.bin");
    assert_eq!(
        std::fs::read_to_string(&staged_paste_path).unwrap(),
        paste_content
    );
    assert_eq!(std::fs::read(&staged_blob_path).unwrap(), binary_payload);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&staged_blob_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o400
        );
    }

    model.push_turn(vec![
        vec![
            ("read", json!({"path": staged_paste_path.to_str().unwrap()})),
            (
                "write",
                json!({
                    "path": staged_paste_path.to_str().unwrap(),
                    "content": "overwrite-staged"
                }),
            ),
        ],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "read staged attachment").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        !results[0].1 && results[0].2.contains("secret-paste-line-1"),
        "staged session file must be readable without approval: {:?}",
        results[0]
    );
    assert!(
        results[1].1 && results[1].2.contains("session-owned"),
        "staged session file must deny writes as session-owned: {:?}",
        results[1]
    );

    let overflow_payload = b"{\"event\":\"from-hub\"}".to_vec();
    let stored_event =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*session_files)
            .put(
                session_id.clone(),
                "event.json".into(),
                overflow_payload.clone(),
                CancellationToken::new(),
            )
            .await
            .expect("store overflow event file");
    let event_local_path = stored_event.path.to_str().unwrap().to_owned();
    live_session(&server, &session_id)
        .line("main")
        .unwrap()
        .context()
        .input(dim_agent_types::InputMessageData {
            blocks: vec![dim_agent_types::InputBlock::Raw {
                text: format!(
                    "<dim-event source=\"hub\" type=\"alert\" file=\"{event_local_path}\" bytes=\"{}\"/>",
                    overflow_payload.len()
                ),
                key: None,
                retire: false,
            }],
            user: Some(dim_agent_types::UserInput {
                content: vec![dim_agent_types::ContentBlock::Text {
                    text: "handle hub event".into(),
                }],
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let event_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&**captured.last().unwrap()).unwrap()
    };
    let staged_event_path = remote_a_home
        .join(".dim")
        .join("session-files")
        .join(&session_id)
        .join(&stored_event.file_id)
        .join("event.json");
    assert!(
        event_request_json.contains("env=\\\"worker-a\\\"")
            && event_request_json.contains(staged_event_path.to_str().unwrap())
            && !event_request_json.contains(&event_local_path),
        "dim-event overflow file must stage onto worker-a without leaking local path: {event_request_json}"
    );
    assert_eq!(std::fs::read(&staged_event_path).unwrap(), overflow_payload);

    let attach_b = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-b",
                "makeDefault": true
            }),
        )
        .await;
    assert!(attach_b.get("error").is_none(), "{attach_b}");
    run_turn(&mut client, &session_id, "switched to worker-b").await;

    let switch_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&**captured.last().unwrap()).unwrap()
    };
    let staged_b_paste_path = remote_b_home
        .join(".dim")
        .join("session-files")
        .join(&session_id)
        .join(&paste_id)
        .join("paste.txt");
    assert!(
        switch_request_json.contains("env: worker-b")
            && switch_request_json.contains(staged_b_paste_path.to_str().unwrap()),
        "switching defaultEnv to worker-b must stage attachments onto worker-b: {switch_request_json}"
    );
    assert_eq!(
        std::fs::read_to_string(&staged_b_paste_path).unwrap(),
        paste_content
    );

    let detach_a = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detach_a.get("error").is_none(), "{detach_a}");
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_b.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_b).await;

    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-b").unwrap())
        .is_empty()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "worker-b services did not unmount"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let offline_paste = "offline-paste-only\n";
    let put_offline = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session_id, "text": offline_paste}),
        )
        .await;
    assert!(put_offline.get("error").is_none(), "{put_offline}");
    let offline_id = put_offline["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let offline_local_path = put_offline["result"]["path"].as_str().unwrap().to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "user": {
                    "content": [{
                        "type": "attachment",
                        "fileId": offline_id,
                        "name": "paste.txt",
                        "bytes": offline_paste.len(),
                        "text": format!("[Pasted text: {offline_local_path} (1 lines)]")
                    }]
                }
            }),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let offline_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&**captured.last().unwrap()).unwrap()
    };
    assert!(
        offline_request_json.contains("unavailable on offline env worker-b")
            && offline_request_json.contains(&offline_id)
            && !offline_request_json.contains(&offline_local_path),
        "offline remote-only session must report unavailability without leaking local path: {offline_request_json}"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_only_session_preserves_legacy_output_and_attachment_format() {
    let home = Home::new();
    let mut huge = String::new();
    for line in 1..=900 {
        huge.push_str(&format!(
            "local-huge-line-{line:04}-0123456789abcdef0123456789abcdef\n"
        ));
    }
    std::fs::write(home.local_dir().join("huge.txt"), &huge).unwrap();

    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![
            ("read", json!({"path": "huge.txt"})),
            (
                "exec",
                json!({
                    "command": "sh -c 'i=0; while [ $i -lt 700 ]; do printf \"local-exec-%04d-0123456789abcdef0123456789abcdef\\n\" \"$i\"; i=$((i+1)); done'"
                }),
            ),
        ],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let paste = "local-paste-text\n";
    let put = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session_id, "text": paste}),
        )
        .await;
    assert!(put.get("error").is_none(), "{put}");
    let paste_id = put["result"]["attachmentId"].as_str().unwrap().to_owned();
    let paste_path = put["result"]["path"].as_str().unwrap().to_owned();
    let legacy_text = format!("[Pasted text: {paste_path} (1 lines)]");

    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "user": {
                    "content": [{
                        "type": "attachment",
                        "fileId": paste_id,
                        "name": "paste.txt",
                        "bytes": paste.len(),
                        "text": legacy_text
                    }]
                }
            }),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        !results[0].1 && results[0].2.contains("Full output:") && !results[0].2.contains("Env:"),
        "local-only read offload must keep legacy format without Env prefix: {:?}",
        results[0]
    );
    assert!(
        !results[1].1
            && results[1].2.contains("Output saved to:")
            && !results[1].2.contains("Env:"),
        "local-only exec output must keep legacy format without Env prefix: {:?}",
        results[1]
    );

    let first_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&*captured[0]).unwrap()
    };
    assert!(
        first_request_json.contains(&legacy_text) && !first_request_json.contains("| env:"),
        "local-only attachment must keep legacy text untouched: {first_request_json}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_exec_large_output_preserves_absent_host_path_and_preview() {
    use dim_agent_capabilities::environment::{RemoteHostInfo, RemoteShellStatus};
    use dim_agent_capabilities::host_platform::{
        ExecShellRuntime, Os, OutputEncoding, OutputPathReply, ShellEdition, ShellSource,
        SpawnReply, SpawnRequest, WaitReply, WaitRequest, WaitStatus,
    };
    use rutis::host::CtxHost;
    use rutis_bridge::session::{
        Error as BridgeError, HostDispatch, Reply as BridgeReply, Value as BridgeValue, host_key,
    };
    use std::collections::HashMap;

    struct UnusedFsHost;
    impl HostDispatch for UnusedFsHost {
        fn methods(&self) -> Option<Value> {
            Some(json!({}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Err(BridgeError::value("unused"))
        }
    }

    struct AbsentPathDescribe {
        target: &'static str,
        remote_home: String,
        remote_root: String,
    }
    impl HostDispatch for AbsentPathDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Ok(BridgeValue::from(json!({
                "target": self.target,
                "os": "linux",
                "arch": "x86_64",
                "home": self.remote_home,
                "roots": [self.remote_root],
                "services": ["fileStorage", "hostPlatform"]
            })))
        }
    }

    struct AbsentPathPlatform {
        remote_home: String,
        remote_root: String,
        tasks: Arc<Mutex<HashMap<String, (String, String)>>>,
    }
    impl HostDispatch for AbsentPathPlatform {
        fn methods(&self) -> Option<Value> {
            Some(json!({
                "info": "async",
                "spawn": "async",
                "wait": "async",
                "kill": "async",
                "settle": "async",
                "tail": "async",
                "retainOutput": "async"
            }))
        }
        fn invoke(&self, method: &str, args: BridgeValue) -> BridgeReply {
            let mut arg_list = match args {
                BridgeValue::List(items) => items.into_iter(),
                other => vec![other].into_iter(),
            };
            match method {
                "info" => {
                    let info = RemoteHostInfo {
                        os: Os::Linux,
                        arch: "x86_64".into(),
                        home: self.remote_home.clone(),
                        timezone: None,
                        exec_root: self.remote_root.clone(),
                        platform_roots: vec![self.remote_root.clone()],
                        exec_shell: RemoteShellStatus::Available(ExecShellRuntime {
                            executable_path: "/bin/sh".into(),
                            edition: ShellEdition::Sh,
                            source: ShellSource::Fallback,
                            output_encoding: OutputEncoding::Utf8,
                        }),
                    };
                    Ok(BridgeValue::from(serde_json::to_value(info).unwrap()))
                }
                "spawn" => {
                    let req: SpawnRequest =
                        serde_json::from_value(arg_list.next().unwrap().json().unwrap()).unwrap();
                    let output_path = format!("{}/{}.log", req.output_dir, req.task_id);
                    self.tasks
                        .lock()
                        .unwrap()
                        .insert(req.task_id.clone(), (req.command, output_path.clone()));
                    let reply = SpawnReply {
                        task_id: req.task_id,
                        output_path: Some(output_path),
                    };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "retainOutput" => {
                    let task_id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let output_path = self.tasks.lock().unwrap()[&task_id].1.clone();
                    let reply = OutputPathReply { output_path };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "tail" => Ok(BridgeValue::from(json!({
                    "text": "remote-bg-running-tail",
                    "totalBytes": 42_000,
                    "truncated": false
                }))),
                "wait" => {
                    let req: WaitRequest =
                        serde_json::from_value(arg_list.next().unwrap().json().unwrap()).unwrap();
                    let (command, output_path) = self.tasks.lock().unwrap()[&req.task_id].clone();
                    if command == "accepted-then-dropped" {
                        return Err(BridgeError::binding(
                            "disconnected",
                            "reply lost".to_owned(),
                            None,
                        ));
                    }
                    let (status, exit_code, preview) = match command.as_str() {
                        "fg-ok" => (WaitStatus::Exited, Some(0), "remote-fg-ok-preview"),
                        "fg-fail" => (WaitStatus::Exited, Some(1), "remote-fg-fail-preview"),
                        "fg-timeout" => (WaitStatus::TimedOut, None, "remote-fg-timeout-preview"),
                        "fg-cancel" => (WaitStatus::Cancelled, None, "remote-fg-cancel-preview"),
                        "bg-ok" => (WaitStatus::Exited, Some(0), "remote-bg-ok-preview"),
                        other => panic!("unexpected command {other}"),
                    };
                    let reply = WaitReply {
                        status,
                        text: None,
                        exit_code,
                        signal: None,
                        duration_ms: 25,
                        output_path: Some(output_path),
                        output_bytes: 42_000,
                        output_truncated: false,
                        preview: preview.into(),
                        preview_truncated: true,
                        failure: None,
                        failure_note: None,
                    };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "kill" | "settle" => Ok(BridgeValue::from(Value::Null)),
                other => Err(BridgeError::value(format!("unexpected method {other}"))),
            }
        }
    }

    struct AbsentRemotePlugin {
        target: &'static str,
        remote_home: String,
        remote_root: String,
    }
    impl rutis::host::DynPlugin for AbsentRemotePlugin {
        fn name(&self) -> &str {
            "absent-remote-env"
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let remote_home = self.remote_home.clone();
            let remote_root = self.remote_root.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fileStorage@{target}")),
                    Arc::new(UnusedFsHost),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(AbsentPathPlatform {
                        remote_home: remote_home.clone(),
                        remote_root: remote_root.clone(),
                        tasks: Arc::new(Mutex::new(HashMap::new())),
                    }),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(AbsentPathDescribe {
                        target,
                        remote_home,
                        remote_root,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    let absent_root = format!("/nonexistent-remote-host-{}", uuid::Uuid::new_v4());
    let remote_home = format!("{absent_root}/home");
    let remote_work = format!("{absent_root}/work");
    assert!(!Path::new(&absent_root).exists());

    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![
            (
                "exec",
                json!({"command": "fg-ok", "title": "Foreground ok", "env": "remote-absent"}),
            ),
            (
                "exec",
                json!({"command": "fg-fail", "title": "Foreground fail", "env": "remote-absent"}),
            ),
            (
                "exec",
                json!({"command": "fg-timeout", "title": "Foreground timeout", "env": "remote-absent"}),
            ),
            (
                "exec",
                json!({"command": "fg-cancel", "title": "Foreground cancel", "env": "remote-absent"}),
            ),
        ],
        vec![],
    ]);
    let server = launch_server(&home, model.clone(), false).await;
    let view = server.root().plugin(AbsentRemotePlugin {
        target: "remote-absent",
        remote_home: remote_home.clone(),
        remote_root: remote_work,
    });
    wait_fiber_active(&view).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let target = MountTarget::remote("remote-absent").unwrap();
    envs.wait_target(
        &target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("remote-absent mounted");

    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "remote-absent"],
                "permissionPolicy": {
                    "preset": "workspace-write",
                    "allowedTools": ["exec"]
                }
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    run_turn(&mut client, &session_id, "run remote foreground execs").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 4, "{results:?}");

    let expected_prefix = format!("{remote_home}/.dim/exec/{session_id}/");
    for (index, (expect_error, expected_note, expected_preview, expect_structured_path)) in [
        (false, None, "remote-fg-ok-preview", true),
        (
            true,
            Some("Command exited with code 1."),
            "remote-fg-fail-preview",
            true,
        ),
        (
            true,
            Some("Command timed out."),
            "remote-fg-timeout-preview",
            true,
        ),
        (
            true,
            Some("Command cancelled."),
            "remote-fg-cancel-preview",
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (_, is_error, content, structured) = &results[index];
        assert_eq!(
            *is_error, expect_error,
            "case {index}: {:?}",
            results[index]
        );
        assert!(
            content.contains("Env: remote-absent")
                && content.contains(&format!("Output saved to: {expected_prefix}"))
                && content.contains("Output bytes: 42000")
                && content.contains("Preview:\n")
                && content.contains(expected_preview),
            "case {index} missing expected fields: {content}"
        );
        if let Some(note) = expected_note {
            assert!(
                content.contains(note),
                "case {index} missing note: {content}"
            );
        }
        if expect_structured_path {
            let fields = structured.as_ref().expect("structuredContent");
            assert_eq!(fields["env"], "remote-absent", "{fields}");
            let output_path = fields["outputPath"].as_str().expect("outputPath");
            assert!(output_path.starts_with(&expected_prefix), "{output_path}");
            assert!(!Path::new(output_path).exists(), "{output_path}");
        }
    }

    model.push_turn(vec![
        vec![(
            "exec",
            json!({
                "command": "bg-ok",
                "title": "Background ok",
                "env": "remote-absent",
                "runInBackground": true
            }),
        )],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "run remote background exec").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    let bg_task_id = results
        .last()
        .and_then(|entry| entry.3.as_ref())
        .and_then(|fields| fields["taskId"].as_str())
        .expect("background taskId")
        .to_owned();

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    let bg_ended = loop {
        let current_events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let ended = current_events.iter().find_map(|event| match &event.kind {
            EventKind::ExecEnded(data) if data.task_id == bg_task_id => Some(data.clone()),
            _ => None,
        });
        let wake_seen = {
            let captured = requests.lock().unwrap();
            captured.iter().any(|req| {
                let serialized = serde_json::to_string(&**req).unwrap();
                serialized.contains("<dim-notification") && serialized.contains(&bg_task_id)
            })
        };
        if let Some(ended) = ended
            && wake_seen
        {
            break ended;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for remote background exec completion"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let ToolContent::Text(bg_text) = &bg_ended.result.content else {
        panic!("expected text background result");
    };
    assert!(
        bg_text.contains("Env: remote-absent")
            && bg_text.contains(&format!("Output saved to: {expected_prefix}"))
            && bg_text.contains("Output bytes: 42000")
            && bg_text.contains("Command completed.")
            && bg_text.contains("Preview:\n")
            && bg_text.contains("remote-bg-ok-preview"),
        "background completion missing expected fields: {bg_text}"
    );
    let bg_fields = bg_ended
        .result
        .structured_content
        .as_ref()
        .expect("background structuredContent");
    assert_eq!(bg_fields["env"], "remote-absent", "{bg_fields:?}");
    let bg_output_path = bg_fields["outputPath"]
        .as_str()
        .expect("background outputPath");
    assert!(
        bg_output_path.starts_with(&expected_prefix),
        "{bg_output_path}"
    );
    assert!(!Path::new(bg_output_path).exists(), "{bg_output_path}");

    let wake_request_json = {
        let captured = requests.lock().unwrap();
        captured
            .iter()
            .rev()
            .map(|req| serde_json::to_string(&**req).unwrap())
            .find(|text| text.contains("<dim-notification") && text.contains(&bg_task_id))
            .expect("captured wake request")
    };
    assert!(
        wake_request_json.contains("remote-bg-ok-preview")
            && wake_request_json.contains(bg_output_path),
        "wake notification must carry remote preview and output path: {wake_request_json}"
    );
    assert!(!Path::new(&absent_root).exists());

    model.push_turn(vec![
        vec![(
            "exec",
            json!({"command":"accepted-then-dropped","env":"remote-absent"}),
        )],
        vec![],
    ]);
    let attached = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": session_id, "target": "remote-absent", "onDemand": true}),
        )
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &session_id, "accepted then disconnected").await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    let (_, failed, text, structured) = results.last().expect("the dropped wait result");
    assert!(*failed, "{text}");
    assert!(
        text.contains("its outcome is unknown") && !text.contains("was not sent"),
        "{text}"
    );
    assert_eq!(
        structured.as_ref().expect("structured content")["code"],
        "env_offline"
    );

    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instruction_settings_follow_the_default_environment_without_fallback() {
    use dim_agent_capabilities::prompt::testing::instruction_reads;
    async fn request(
        client: &mut Client,
        model: &CapturingScriptedModel,
        id: &str,
        text: &str,
    ) -> Arc<ModelRequest> {
        let before = model.requests.lock().unwrap().len();
        model.push_turn(vec![vec![]]);
        run_turn(client, id, text).await;
        let requests = model.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            before + 1,
            "missing or extra request for {id} {text}"
        );
        let request = &requests[before];
        assert_eq!(
            request.metadata.as_ref().unwrap().session_id.as_deref(),
            Some(id)
        );
        request.clone()
    }

    let home = Home::new();
    let project = home.worker_a().join("AGENTS.md");
    let user = home.worker_b().join("AGENTS.md");
    let local = home.local_dir().join("AGENTS.md");
    std::fs::write(&project, "REMOTE_PROJECT_RULE").unwrap();
    std::fs::write(&user, "REMOTE_USER_RULE").unwrap();
    std::fs::write(&local, [0xff]).unwrap();
    let local_user = home.0.join("user/AGENTS.md");
    std::fs::create_dir_all(local_user.parent().unwrap()).unwrap();
    std::fs::write(&local_user, "LOCAL_USER_RULE").unwrap();
    let (model, _) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    let (view, task) = mount_remote_with_home(
        &server,
        "remote",
        vec![home.worker_a(), home.worker_b()],
        home.worker_b(),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let mut create = json!({"cwd":home.local_dir(),
        "envs":["local",{"target":"remote","cwd":home.worker_a()}],
        "defaultEnv":"remote","projectInstructions":"off"});
    let session = client.rpc("session.create", create.clone()).await;
    let id = session["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{session}"));
    let mut previous = request(&mut client, &model, id, "remote user").await;
    let first = serde_json::to_string(&previous.messages).unwrap();
    assert!(first.contains("REMOTE_USER_RULE") && !first.contains("REMOTE_PROJECT_RULE"));
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (0, 1)
    );
    for (target, expected, absent) in [
        ("local", "LOCAL_USER_RULE", "REMOTE_USER_RULE"),
        ("remote", "REMOTE_USER_RULE", "LOCAL_USER_RULE"),
    ] {
        let switched = client
            .rpc(
                "session.env.set_default",
                json!({"sessionId":id,"target":target}),
            )
            .await;
        assert_eq!(switched["result"]["defaultEnv"], target, "{switched}");
        let current = request(&mut client, &model, id, &format!("switched to {target}")).await;
        let delta = serde_json::to_string(&current.messages[previous.messages.len()..]).unwrap();
        assert!(
            delta.contains(expected) && !delta.contains(absent),
            "{delta}"
        );
        assert!(!delta.contains("REMOTE_PROJECT_RULE"));
        previous = current;
    }
    assert_eq!(
        (instruction_reads(&local), instruction_reads(&project)),
        (0, 0)
    );
    let before = instruction_reads(&user);
    create["projectInstructions"] = json!("auto");
    create["userInstructions"] = json!("off");
    let second = client.rpc("session.create", create).await;
    let second_id = second["result"]["sessionId"].as_str().unwrap();
    let project_request = request(&mut client, &model, second_id, "remote project").await;
    let body = serde_json::to_string(&project_request.messages).unwrap();
    assert!(body.contains("REMOTE_PROJECT_RULE") && !body.contains("REMOTE_USER_RULE"));
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (1, before)
    );
    for field in ["projectInstructions", "userInstructions"] {
        let before = instruction_reads(&user);
        let alias = client
            .rpc(
                "session.create",
                json!({
                    "envs":[{"target":"remote","cwd":home.worker_b()}],
                    "defaultEnv":"remote",field:"off"
                }),
            )
            .await;
        assert!(alias.get("error").is_none(), "{alias}");
        let alias_id = alias["result"]["sessionId"].as_str().unwrap();
        let shared = request(&mut client, &model, alias_id, "shared path").await;
        assert!(
            serde_json::to_string(&shared.messages)
                .unwrap()
                .contains("REMOTE_USER_RULE"),
            "{field} off left the enabled source unread"
        );
        assert_eq!(instruction_reads(&user), before + 1, "{field}");
    }
    server.shutdown();
    server.join().await.unwrap();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
}

const ON_DEMAND_NOT_SENT_TEXT: &str = "Environment `worker-a` is not connected right now, which is its normal on-demand state, not a failure. The call was not sent and will not be replayed. Do not ask the user to reconnect it and do not fall back to another environment; start it per the host's instructions, then call the tool again.";

const ON_DEMAND_UNKNOWN_TEXT: &str = "Environment `worker-a` is not connected now. If this call was already sent, its outcome is unknown; check the result before deciding to repeat it. Do not ask the user to reconnect, do not fall back to another environment, and start it per the host's instructions.";
const UNMARKED_OFFLINE_TEXT: &str = "Environment `worker-a` is currently offline. Do not fall back to another environment; ask the user to reconnect or switch environments.";
const UNMARKED_DISCONNECTED_TEXT: &str = "Environment `worker-a` is currently offline. The command was already sent, so its outcome is unknown; check the result before deciding to repeat it. Do not fall back to another environment; ask the user to reconnect or switch environments.";
const UNMARKED_OFFLINE_TEXT_WORKER_B: &str = "Environment `worker-b` is currently offline. Do not fall back to another environment; ask the user to reconnect or switch environments.";

fn stored_session_config(path: &Path, session_id: &str) -> Value {
    let connection = rusqlite::Connection::open(path).expect("session store opens");
    let stored: String = connection
        .query_row(
            "SELECT config FROM agent_sessions WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .expect("session config is stored");
    serde_json::from_str(&stored).expect("stored session config is JSON")
}

fn prompt_json(request: &ModelRequest) -> String {
    serde_json::to_string(request).expect("model request serializes")
}

fn assert_prompt(request: &ModelRequest, expected: &str) {
    let request_json = prompt_json(request);
    assert!(
        request_json.contains(expected),
        "prompt is missing {expected}: {request_json}"
    );
}

#[test]
fn the_environment_list_rejects_a_nested_mark() {
    let parsed = serde_json::from_str::<dim_agent_runtime::SessionEnvironmentsConfig>(
        r#"{"envs":{"box":{"cwd":"/home/box"}},"defaultEnv":"box","onDemandEnvs":["box"]}"#,
    );
    assert!(
        parsed.is_err(),
        "the stored environment list must not accept a second shape for the mark"
    );
}

async fn wait_environment_offline(server: &RunningServer, name: &str) {
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let target = MountTarget::remote(name).expect("valid target");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs.available_services(&target).is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "environment `{name}` did not finish disconnecting"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_demand_target_never_connected_reports_not_started_without_approval_or_dispatch() {
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "touch never-dispatched.txt"}))],
        vec![],
    ]);
    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": true
                }],
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let env_state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(env_state["result"]["envs"][0]["target"], "worker-a");
    assert_eq!(
        env_state["result"]["envs"][0]["onDemand"], true,
        "{env_state}"
    );
    assert_eq!(
        env_state["result"]["envs"][0]["online"], false,
        "{env_state}"
    );

    run_turn(&mut client, &session_id, "start the sandbox first").await;

    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "a rejected on-demand call must not ask for approval: {:?}",
        client.notices
    );
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(results[0].1, "{:?}", results[0]);
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);
    assert!(
        results[0]
            .3
            .as_ref()
            .is_some_and(|structured| structured["code"] == "env_offline"),
        "{:?}",
        results[0]
    );
    assert!(
        !home.worker_a().join("never-dispatched.txt").exists(),
        "a rejected on-demand call must not be dispatched"
    );
    let request = requests.lock().unwrap()[0].clone();
    assert_prompt(&request, "status=\\\"not_started\\\"");
    assert_prompt(
        &request,
        "If a target environment's status is `offline`, report it to the user",
    );
    assert_prompt(&request, "Environment `worker-a` starts on demand");
    assert!(
        !prompt_json(&request).contains("status=\\\"offline\\\""),
        "a marked target must never be shown as offline"
    );

    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let online = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(online["result"]["envs"][0]["online"], true, "{online}");
    assert_eq!(online["result"]["envs"][0]["onDemand"], true, "{online}");
    let after_mount = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    assert_eq!(
        tool_results(&after_mount).len(),
        results.len(),
        "a rejected on-demand call must not be replayed once the target connects"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unmarked_target_keeps_the_offline_wording_unchanged() {
    let home = Home::new();
    let (model, requests) =
        CapturingScriptedModel::new(vec![vec![("exec", json!({"command": "echo hi"}))], vec![]]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{"target": "worker-a", "cwd": home.worker_a()}],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let env_state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(
        env_state["result"]["envs"][0]["onDemand"], false,
        "{env_state}"
    );

    run_turn(&mut client, &session_id, "run without the sandbox").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, UNMARKED_OFFLINE_TEXT, "{:?}", results[0]);
    let request = requests.lock().unwrap()[0].clone();
    assert_prompt(&request, "status=\\\"offline\\\"");
    assert_prompt(
        &request,
        "If a target environment is offline, report it to the user instead of falling back to another environment.",
    );
    let request_json = prompt_json(&request);
    assert!(
        !request_json.contains("not_started") && !request_json.contains("starts on demand"),
        "an unmarked target must keep today's prompt: {request_json}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_on_demand_and_unmarked_targets_each_keep_their_own_rule() {
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![
            ("exec", json!({"command": "echo marked"})),
            (
                "exec",
                json!({"command": "echo unmarked", "env": "worker-b"}),
            ),
        ],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [
                    {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true},
                    {"target": "worker-b", "cwd": home.worker_b()}
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    run_turn(&mut client, &session_id, "one marked and one plain").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);
    assert_eq!(
        results[1].2, UNMARKED_OFFLINE_TEXT_WORKER_B,
        "{:?}",
        results[1]
    );
    let request = requests.lock().unwrap()[0].clone();
    assert_prompt(
        &request,
        "<environment id=\\\"worker-a\\\" status=\\\"not_started\\\"",
    );
    assert_prompt(
        &request,
        "<environment id=\\\"worker-b\\\" status=\\\"offline\\\"",
    );
    assert_prompt(
        &request,
        "If a target environment's status is `offline`, report it to the user",
    );
    assert_prompt(&request, "Environment `worker-a` starts on demand");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_demand_mark_survives_restart_and_fork() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "echo before restart"}))],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": true
                }]
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let online = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(online["result"]["envs"][0]["online"], true, "{online}");
    assert_eq!(online["result"]["envs"][0]["onDemand"], true, "{online}");

    tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose())
        .await
        .expect("the remote view closes before the timeout")
        .expect("the remote view disposes");
    tokio::time::timeout(WAIT_TIMEOUT, task_a)
        .await
        .expect("the remote endpoint ends before the timeout")
        .expect("the remote endpoint closes cleanly");

    let disconnected = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(
        disconnected["result"]["envs"][0]["online"], false,
        "{disconnected}"
    );
    assert_eq!(
        disconnected["result"]["envs"][0]["onDemand"], true,
        "{disconnected}"
    );

    run_turn(&mut client, &session_id, "still not connected").await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);

    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": session_id, "branchId": "main", "limit": 100}),
        )
        .await;
    let cut_at = history["result"]["events"]
        .as_array()
        .expect("history events")
        .iter()
        .rev()
        .find(|event| event["type"] == "turn" && event["name"] == "end")
        .expect("turn end")["sequence"]
        .as_u64()
        .expect("sequence is a number");
    let forked = client
        .rpc(
            "session.fork",
            json!({"sessionId": session_id, "at": cut_at}),
        )
        .await;
    let forked_id = forked["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{forked}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": forked_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let forked_envs = client
        .rpc("session.env.get", json!({"sessionId": forked_id}))
        .await;
    assert_eq!(
        forked_envs["result"]["envs"][0]["onDemand"], true,
        "{forked_envs}"
    );

    let store_path = home.0.join("native").join("dimcode.sqlite");
    let stored = stored_session_config(&store_path, &session_id);
    assert_eq!(stored["onDemandEnvs"], json!(["worker-a"]));
    assert!(
        stored["environments"]
            .as_object()
            .is_some_and(|environments| !environments.contains_key("onDemandEnvs")),
        "the stored environments block must stay readable by older versions: {stored}"
    );
    assert_eq!(
        stored["environments"]["envs"]["worker-a"]["cwd"],
        json!(home.worker_a())
    );

    server.shutdown();
    server.join().await.unwrap();

    let (restarted_model, restarted_requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "echo after restart"}))],
        vec![],
    ]);
    let server = launch_server(&home, restarted_model, false).await;
    let mut client = Client::connect(&server).await;
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let restarted = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(
        restarted["result"]["envs"][0]["onDemand"], true,
        "{restarted}"
    );
    assert_eq!(
        restarted["result"]["envs"][0]["online"], false,
        "{restarted}"
    );

    run_turn(&mut client, &session_id, "after restart").await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(results[1].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[1]);
    let request = restarted_requests.lock().unwrap()[0].clone();
    assert_prompt(&request, "status=\\\"not_started\\\"");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_demand_marks_are_rejected_for_local_e2b_and_provisioned_targets() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let local = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "local",
                    "cwd": home.local_dir(),
                    "onDemand": true
                }]
            }),
        )
        .await;
    assert_eq!(
        local["error"]["data"]["appError"], "invalid_params",
        "{local}"
    );

    let provisioned = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "sandbox",
                    "onDemand": true,
                    "provision": "e2b"
                }]
            }),
        )
        .await;
    assert_eq!(
        provisioned["error"]["data"]["appError"], "invalid_params",
        "{provisioned}"
    );

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", {"target": "worker-a", "cwd": home.worker_a()}],
                "defaultEnv": "local"
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let local_attach = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": session_id, "target": "local", "onDemand": true}),
        )
        .await;
    assert_eq!(
        local_attach["error"]["data"]["appError"], "invalid_params",
        "{local_attach}"
    );
    let provisioned_attach = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": session_id, "onDemand": true, "provision": "e2b"}),
        )
        .await;
    assert_eq!(
        provisioned_attach["error"]["data"]["appError"], "invalid_params",
        "{provisioned_attach}"
    );

    let marked = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "cwd": home.worker_a(),
                "onDemand": true
            }),
        )
        .await;
    assert!(marked.get("error").is_none(), "{marked}");
    let envs = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        envs["result"]["envs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["target"] == "worker-a" && entry["onDemand"] == true),
        "{envs}"
    );
    let store_path = home.0.join("native").join("dimcode.sqlite");
    let stored = stored_session_config(&store_path, &session_id);
    assert_eq!(stored["onDemandEnvs"], json!(["worker-a"]), "{stored}");
    assert!(
        stored["environments"]
            .as_object()
            .is_some_and(|environments| !environments.contains_key("onDemandEnvs")),
        "a stored environment change must keep the single environments shape: {stored}"
    );

    let takeover = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "provision": "e2b"
            }),
        )
        .await;
    assert_eq!(
        takeover["error"]["data"]["appError"], "invalid_params",
        "{takeover}"
    );

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let stored = stored_session_config(&store_path, &session_id);
    assert!(
        stored.get("onDemandEnvs").is_none(),
        "detaching a target must drop its mark: {stored}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_time_disconnect_never_dispatches_an_on_demand_call() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "touch approval-marker.txt"}))],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": true
                }],
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "ask first"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(approval["params"]["call"]["name"], "exec");
    let request_id = approval["params"]["requestId"].as_str().unwrap().to_owned();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    wait_environment_offline(&server, "worker-a").await;
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": request_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);
    assert!(
        !home.worker_a().join("approval-marker.txt").exists(),
        "a call disconnected while its approval was pending must not be dispatched"
    );

    server.shutdown();
    server.join().await.unwrap();
}

async fn drop_during_exec_wait(
    server: &RunningServer,
    client: &mut Client,
    home: &Home,
    on_demand: bool,
    marker: &str,
    view: FiberView,
    task: tokio::task::JoinHandle<()>,
) -> (String, Option<Value>, bool) {
    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": on_demand
                }],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "drop while waiting"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");

    let path = home.worker_a().join(marker);
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !path.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the command never reached the environment"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
        .await
        .expect("the remote view closes before the timeout")
        .expect("the remote view disposes");
    tokio::time::timeout(WAIT_TIMEOUT, task)
        .await
        .expect("the remote endpoint ends before the timeout")
        .expect("the remote endpoint closes cleanly");
    wait_environment_offline(server, "worker-a").await;
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    let (_, is_error, text, structured) = results.into_iter().next().unwrap();
    (text, structured, is_error)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_exec_wait_keeps_the_base_failure_text_for_every_target() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "exec",
            json!({"command": "touch marked-drop.txt && sleep 300"}),
        )],
        vec![],
        vec![(
            "exec",
            json!({"command": "touch plain-drop.txt && sleep 300"}),
        )],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let marked = drop_during_exec_wait(
        &server,
        &mut client,
        &home,
        true,
        "marked-drop.txt",
        view,
        task,
    )
    .await;

    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let plain = drop_during_exec_wait(
        &server,
        &mut client,
        &home,
        false,
        "plain-drop.txt",
        view,
        task,
    )
    .await;

    for (on_demand, (text, structured, is_error)) in [(true, marked), (false, plain)] {
        assert!(is_error, "{text}");
        let code = structured
            .as_ref()
            .and_then(|value| value["code"].as_str())
            .unwrap_or_default();
        match (on_demand, code) {
            (true, "env_offline") => assert_eq!(text, ON_DEMAND_UNKNOWN_TEXT, "{text}"),
            (true, "exec_wait_failed") => assert!(
                text.starts_with(
                    "exec wait failed: remote call hostPlatform@worker-a.wait failed:"
                ),
                "{text}"
            ),
            (false, "env_offline") => assert_eq!(text, UNMARKED_DISCONNECTED_TEXT, "{text}"),
            (false, "exec_wait_failed") => assert!(
                text.starts_with(
                    "exec wait failed: remote call hostPlatform@worker-a.wait failed:"
                ),
                "{text}"
            ),
            _ => panic!("unexpected disconnection result: {on_demand} {code:?} {text}"),
        }
        assert!(
            !text.contains("was not sent") && !text.contains("not executed"),
            "a call that may have been sent must not be reported as not sent: {text}"
        );
    }

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachments_on_a_marked_target_do_not_call_it_offline() {
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![vec![]]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{"target": "worker-a", "cwd": home.worker_a(), "onDemand": true}]
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let paste = "on-demand-paste\n";
    let put = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session_id, "text": paste}),
        )
        .await;
    assert!(put.get("error").is_none(), "{put}");
    let attachment_id = put["result"]["attachmentId"].as_str().unwrap().to_owned();
    let local_path = put["result"]["path"].as_str().unwrap().to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "user": {
                    "content": [{
                        "type": "attachment",
                        "fileId": attachment_id.clone(),
                        "name": "paste.txt",
                        "bytes": paste.len(),
                        "text": format!("[Pasted text: {local_path} (1 lines)]")
                    }]
                }
            }),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let request_json = prompt_json(requests.lock().unwrap().last().expect("model request"));
    assert!(
        request_json.contains("unavailable until the on-demand env worker-a starts"),
        "{request_json}"
    );
    assert!(
        !request_json.contains("unavailable on offline env worker-a"),
        "{request_json}"
    );
    assert!(!request_json.contains(&local_path), "{request_json}");
    assert!(
        request_json.contains("status=\\\"not_started\\\""),
        "{request_json}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_approval_dropped_on_a_marked_target_keeps_the_not_sent_text() {
    let home = Home::new();
    let outside_dir = home.0.join("outside");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside = outside_dir.join("secret.txt");
    std::fs::write(&outside, "TOP_SECRET").unwrap();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![("read", json!({"path": outside.to_str().unwrap()}))],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote_with_roots(&server, "worker-a", vec![home.0.clone()]).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": true
                }],
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "read outside"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(approval["params"]["call"]["name"], "read");
    assert_eq!(
        approval["params"]["call"]["input"]["env"], "worker-a",
        "{approval}"
    );
    let request_id = approval["params"]["requestId"].as_str().unwrap().to_owned();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    wait_environment_offline(&server, "worker-a").await;
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": request_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(results[0].1, "{:?}", results[0]);
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_create_without_envs_clears_inherited_default_environments() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let mut defaults = dim_agent_runtime::SessionConfig {
        tools: None,
        ..Default::default()
    };
    defaults.environments = Some(
        serde_json::from_value(json!({
            "envs": {
                "local": {"cwd": home.local_dir().to_string_lossy()}
            },
            "defaultEnv": "local"
        }))
        .expect("default environments parse"),
    );
    defaults.on_demand_envs = ["local".to_owned()].into();
    let server = launch_server_with_defaults(&home, model, false, defaults).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc("session.create", json!({"cwd": home.worker_b()}))
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let envs = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(
        envs["result"]["envs"].as_array().unwrap().len(),
        1,
        "{envs}"
    );
    assert_eq!(envs["result"]["envs"][0]["target"], "local", "{envs}");
    assert_eq!(
        envs["result"]["envs"][0]["cwd"],
        json!(home.worker_b().to_string_lossy()),
        "a create without envs must not inherit the server default environments: {envs}"
    );
    assert_eq!(
        envs["result"]["envs"][0]["onDemand"], false,
        "a create without envs must not inherit marks: {envs}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_store_writes_keep_listed_marks_and_drop_removed_ones() {
    let home = Home::new();
    let (model, _) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"envs":[
                {"target":"worker-a","cwd":home.worker_a(),"onDemand":true},
                {"target":"worker-b","cwd":home.worker_b()}
            ]}),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let store_path = home.0.join("native").join("dimcode.sqlite");
    let listed = json!({
        "envs": {
            "worker-a": {"cwd": home.worker_a()},
            "worker-b": {"cwd": home.worker_b()}
        },
        "defaultEnv": "worker-a"
    });
    let reduced = json!({
        "envs": {"worker-b": {"cwd": home.worker_b()}},
        "defaultEnv": "worker-b"
    });

    let store = server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap();
    let parse_envs = |value: &Value| {
        serde_json::from_value::<dim_agent_runtime::SessionEnvironmentsConfig>(value.clone())
            .unwrap()
    };

    let kept = store
        .set_session_environments(&id, Some(parse_envs(&listed)), None)
        .await;
    assert!(kept.is_ok(), "{kept:?}");
    assert_eq!(
        stored_session_config(&store_path, &id)["onDemandEnvs"],
        json!(["worker-a"])
    );

    let dropped = store
        .set_session_environments(&id, Some(parse_envs(&reduced)), None)
        .await;
    assert!(dropped.is_ok(), "{dropped:?}");
    let stored = stored_session_config(&store_path, &id);
    assert!(stored.get("onDemandEnvs").is_none(), "{stored}");

    let explicit = store
        .set_session_environments(
            &id,
            Some(parse_envs(&listed)),
            Some(["worker-b".to_owned()].into_iter().collect()),
        )
        .await;
    assert!(explicit.is_ok(), "{explicit:?}");
    assert_eq!(
        stored_session_config(&store_path, &id)["onDemandEnvs"],
        json!(["worker-b"])
    );

    let cleared = store.set_session_environments(&id, None, None).await;
    assert!(cleared.is_ok(), "{cleared:?}");
    let stored = stored_session_config(&store_path, &id);
    assert!(stored.get("environments").is_none(), "{stored}");
    assert!(stored.get("onDemandEnvs").is_none(), "{stored}");

    store
        .set_session_environments(
            &id,
            Some(parse_envs(&reduced)),
            Some(["worker-a".to_owned()].into_iter().collect()),
        )
        .await
        .unwrap();
    store
        .set_session_environments(&id, Some(parse_envs(&listed)), None)
        .await
        .unwrap();
    let stored = stored_session_config(&store_path, &id);
    assert!(
        stored.get("onDemandEnvs").is_none(),
        "a mark for a target that was not listed before must not come back: {stored}"
    );

    store
        .set_session_environments(
            &id,
            None,
            Some(["worker-a".to_owned()].into_iter().collect()),
        )
        .await
        .unwrap();
    let stored = stored_session_config(&store_path, &id);
    assert!(stored.get("environments").is_none(), "{stored}");
    assert!(stored.get("onDemandEnvs").is_none(), "{stored}");
    store
        .set_session_environments(&id, Some(parse_envs(&listed)), None)
        .await
        .unwrap();
    let stored = stored_session_config(&store_path, &id);
    assert!(
        stored.get("onDemandEnvs").is_none(),
        "a mark without an environment list must not come back: {stored}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_writes_of_an_unusable_mark_never_take_effect() {
    use dim_agent_runtime::TimelineStore;
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![vec![], vec![]]);
    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    run_turn(&mut client, &id, "fork point").await;
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": id, "branchId": "main", "limit": 100}),
        )
        .await;
    let at = history["result"]["events"]
        .as_array()
        .expect("history events")
        .iter()
        .rev()
        .find(|event| event["type"] == "turn" && event["name"] == "end")
        .expect("turn end")["sequence"]
        .as_u64()
        .expect("sequence is a number");

    let store = server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap();
    let mut config: Value =
        serde_json::from_str(&store.session_config_text(&id).await.unwrap().unwrap()).unwrap();
    config["onDemandEnvs"] = json!(["local"]);
    let dest = uuid::Uuid::new_v4().to_string();
    store
        .fork_session(&id, &dest, at, &config.to_string())
        .await
        .unwrap();
    let timeline = store.timeline_store();
    let forked = timeline
        .session_config(&dest)
        .await
        .unwrap()
        .expect("the fork is stored");
    assert!(
        dim_agent_capabilities::environment::SessionEnvironments::from_config(&forked)
            .get()
            .on_demand_envs
            .is_empty(),
        "a local mark must never count"
    );
    let parsed: dim_agent_runtime::SessionConfig = serde_json::from_value(config.clone()).unwrap();
    timeline
        .create_session("direct-mark-write", &parsed)
        .await
        .unwrap();
    let saved = timeline
        .session_config("direct-mark-write")
        .await
        .unwrap()
        .expect("the direct write is stored");
    assert!(
        dim_agent_capabilities::environment::SessionEnvironments::from_config(&saved)
            .get()
            .on_demand_envs
            .is_empty(),
        "a local mark must never count"
    );
    drop(store);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let store_path = home.0.join("native").join("dimcode.sqlite");
    {
        let connection = rusqlite::Connection::open(&store_path).expect("session store opens");
        connection
            .execute(
                "UPDATE agent_sessions SET config=?2 WHERE session_id=?1",
                rusqlite::params![&id, config.to_string()],
            )
            .expect("the stored mark is written");
    }
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;
    let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
    assert!(attached.get("error").is_none(), "{attached}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": id}))
        .await;
    let local = state["result"]["envs"]
        .as_array()
        .expect("environments")
        .iter()
        .find(|entry| entry["target"] == "local")
        .expect("the local environment");
    assert_eq!(local["onDemand"], false, "{state}");
    let switched = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": id, "target": "worker-a"}),
        )
        .await;
    assert!(switched.get("error").is_none(), "{switched}");

    run_turn(&mut client, &id, "after the local mark was written").await;
    let request = requests.lock().unwrap().last().cloned().unwrap();
    let contents = prompt_json(&request);
    assert!(
        !contents.contains("Environment `local` starts on demand"),
        "{contents}"
    );
    assert!(
        !contents.contains("id=\\\"local\\\" status=\\\"not_started\\\""),
        "{contents}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_demand_marks_survive_e2b_ownership_changes() {
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    super::e2b_environment_flow::prepare_mock_e2b(&server, home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let entry = |envs: &Value, target: &str| -> (bool, bool) {
        let env = envs
            .as_array()
            .expect("environments")
            .iter()
            .find(|entry| entry["target"] == target)
            .unwrap_or_else(|| panic!("{target} is missing: {envs}"));
        (
            env["online"].as_bool().expect("online"),
            env["onDemand"].as_bool().expect("onDemand"),
        )
    };

    let recycled = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", {"target": "recycled", "provision": "e2b"}]
            }),
        )
        .await;
    let recycled = recycled["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{recycled}"))
        .to_owned();
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": recycled, "target": "recycled"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let reattached = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": recycled,
                "target": "recycled",
                "cwd": home.worker_b(),
                "makeDefault": true,
                "onDemand": true
            }),
        )
        .await;
    assert!(reattached.get("error").is_none(), "{reattached}");
    assert_eq!(
        entry(&reattached["result"]["envs"], "recycled"),
        (false, true),
        "{reattached}"
    );
    model.push_turn(vec![
        vec![("exec", json!({"command": "echo recycled"}))],
        vec![],
    ]);
    run_turn(
        &mut client,
        &recycled,
        "the recycled name on a plain target",
    )
    .await;
    let request = requests.lock().unwrap().last().cloned().unwrap();
    assert_prompt(&request, "status=\\\"not_started\\\"");
    assert!(
        prompt_json(&request).contains("starts on demand"),
        "the new mark must reach the model"
    );
    let events = chain_events(&live_session(&server, &recycled), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    let (_, failed, text, structured) = results.last().unwrap();
    assert!(*failed, "{text}");
    assert!(
        text.contains("`recycled` is not connected right now")
            && text.contains("The call was not sent and will not be replayed"),
        "{text}"
    );
    assert_eq!(structured.as_ref().unwrap()["code"], "env_offline");

    let mut ids = Vec::new();
    for standalone in [true, false] {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": [
                        "local",
                        {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true}
                    ],
                    "defaultEnv": "worker-a",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        let id = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned();
        ids.push(id.clone());
        let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(attached.get("error").is_none(), "{attached}");
        let mut connect = json!({"name": "worker-a"});
        if !standalone {
            connect["ownerSession"] = json!(id);
        }
        let connected = client.rpc("environments.e2b.connect", connect).await;
        assert!(connected.get("error").is_none(), "{connected}");
        let connected_state = client
            .rpc("session.env.get", json!({"sessionId": id}))
            .await;
        assert_eq!(
            entry(&connected_state["result"]["envs"], "worker-a"),
            (true, true),
            "{connected_state}"
        );
        if standalone {
            let owned = client
                .rpc(
                    "session.env.attach",
                    json!({
                        "sessionId": id,
                        "target": "worker-a",
                        "owner": true,
                        "makeDefault": true
                    }),
                )
                .await;
            assert!(owned.get("error").is_none(), "{owned}");
            assert_eq!(
                entry(&owned["result"]["envs"], "worker-a"),
                (true, true),
                "{owned}"
            );
            let notice = client
                .next_notice(|msg| {
                    msg["method"] == "session.notice"
                        && msg["params"]["data"]["version"] == owned["result"]["version"]
                        && msg["params"]["data"].get("outcome").is_some()
                })
                .await;
            assert_eq!(
                entry(&notice["params"]["data"]["envs"], "worker-a"),
                (true, true),
                "{notice}"
            );
            let owned_state = client
                .rpc("session.env.get", json!({"sessionId": id}))
                .await;
            assert_eq!(
                entry(&owned_state["result"]["envs"], "worker-a"),
                (true, true),
                "{owned_state}"
            );
        }
        let disconnected = client
            .rpc("environments.e2b.disconnect", json!({"name": "worker-a"}))
            .await;
        assert!(disconnected.get("error").is_none(), "{disconnected}");
        let idle = client
            .rpc("session.env.get", json!({"sessionId": id}))
            .await;
        assert_eq!(
            entry(&idle["result"]["envs"], "worker-a"),
            (false, true),
            "{idle}"
        );

        model.push_turn(vec![
            vec![("exec", json!({"command": "echo after disconnect"}))],
            vec![],
        ]);
        run_turn(&mut client, &id, "after the sandbox released the name").await;
        let request = requests.lock().unwrap().last().cloned().unwrap();
        assert_prompt(&request, "status=\\\"not_started\\\"");
        assert!(
            prompt_json(&request).contains("starts on demand"),
            "the mark must keep its rule after the sandbox is gone"
        );
        let events = chain_events(&live_session(&server, &id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let (_, failed, text, structured) = results.last().unwrap();
        assert!(*failed, "{text}");
        assert_eq!(text, ON_DEMAND_NOT_SENT_TEXT);
        assert_eq!(structured.as_ref().unwrap()["code"], "env_offline");

        let history = client
            .rpc(
                "session.history",
                json!({"sessionId": id, "branchId": "main", "limit": 100}),
            )
            .await;
        let at = history["result"]["events"]
            .as_array()
            .expect("history events")
            .iter()
            .rev()
            .find(|event| event["type"] == "turn" && event["name"] == "end")
            .expect("turn end")["sequence"]
            .clone();
        let fork = client
            .rpc("session.fork", json!({"sessionId": id, "at": at}))
            .await;
        let fork = fork["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{fork}"))
            .to_owned();
        let attached = client
            .rpc("session.attach", json!({"sessionId": fork}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");
        let forked = client
            .rpc("session.env.get", json!({"sessionId": fork}))
            .await;
        assert_eq!(
            entry(&forked["result"]["envs"], "worker-a"),
            (false, true),
            "{forked}"
        );

        if standalone {
            let detached = client
                .rpc(
                    "session.env.detach",
                    json!({"sessionId": id, "target": "worker-a"}),
                )
                .await;
            assert!(detached.get("error").is_none(), "{detached}");
            let reused = client
                .rpc(
                    "session.env.attach",
                    json!({
                        "sessionId": id,
                        "target": "worker-a",
                        "cwd": home.worker_b(),
                        "makeDefault": true,
                        "onDemand": true
                    }),
                )
                .await;
            assert!(reused.get("error").is_none(), "{reused}");
            assert_eq!(
                entry(&reused["result"]["envs"], "worker-a"),
                (false, true),
                "{reused}"
            );
            let switched = client
                .rpc(
                    "session.env.set_default",
                    json!({"sessionId": id, "target": "worker-a"}),
                )
                .await;
            assert!(switched.get("error").is_none(), "{switched}");
            assert_eq!(
                entry(&switched["result"]["envs"], "worker-a"),
                (false, true),
                "{switched}"
            );
        }
    }

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;
    for id in ids {
        let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(attached.get("error").is_none(), "{attached}");
        let state = client
            .rpc("session.env.get", json!({"sessionId": id}))
            .await;
        assert_eq!(
            entry(&state["result"]["envs"], "worker-a"),
            (false, true),
            "{state}"
        );
        model.push_turn(vec![
            vec![("exec", json!({"command": "echo after restart"}))],
            vec![],
        ]);
        run_turn(&mut client, &id, "after restart").await;
        let request = requests.lock().unwrap().last().cloned().unwrap();
        assert_prompt(&request, "status=\\\"not_started\\\"");
        assert!(
            prompt_json(&request).contains("starts on demand"),
            "the mark must survive a restart"
        );
        let events = chain_events(&live_session(&server, &id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let (_, failed, text, structured) = results.last().unwrap();
        assert!(*failed, "{text}");
        assert_eq!(text, ON_DEMAND_NOT_SENT_TEXT);
        assert_eq!(structured.as_ref().unwrap()["code"], "env_offline");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_time_mark_added_through_attach_changes_the_disconnect_text() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "exec",
            json!({"command": "touch added-while-approving.txt"}),
        )],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "ask first"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(approval["params"]["call"]["name"], "exec");

    let marked = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "cwd": home.worker_a(),
                "onDemand": true
            }),
        )
        .await;
    assert!(marked.get("error").is_none(), "{marked}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    let worker = state["result"]["envs"]
        .as_array()
        .expect("environments")
        .iter()
        .find(|entry| entry["target"] == "worker-a")
        .expect("worker-a");
    assert_eq!(worker["onDemand"], true, "{state}");

    tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
        .await
        .expect("the remote view closes before the timeout")
        .expect("the remote view disposes");
    tokio::time::timeout(WAIT_TIMEOUT, task)
        .await
        .expect("the remote endpoint ends before the timeout")
        .expect("the remote endpoint closes cleanly");
    wait_environment_offline(&server, "worker-a").await;
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);
    assert_eq!(
        results[0].3.as_ref().unwrap()["code"],
        "env_offline",
        "{:?}",
        results[0]
    );
    assert!(
        !home.worker_a().join("added-while-approving.txt").exists(),
        "the call must not be dispatched"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_time_mark_cleared_through_detach_changes_the_disconnect_text() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "exec",
            json!({"command": "touch cleared-while-approving.txt"}),
        )],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true}
                ],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "ask first"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(approval["params"]["call"]["name"], "exec");

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let reintroduced = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "cwd": home.worker_a(),
                "makeDefault": true
            }),
        )
        .await;
    assert!(reintroduced.get("error").is_none(), "{reintroduced}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    let worker = state["result"]["envs"]
        .as_array()
        .expect("environments")
        .iter()
        .find(|entry| entry["target"] == "worker-a")
        .expect("worker-a");
    assert_eq!(worker["onDemand"], false, "{state}");

    tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
        .await
        .expect("the remote view closes before the timeout")
        .expect("the remote view disposes");
    tokio::time::timeout(WAIT_TIMEOUT, task)
        .await
        .expect("the remote endpoint ends before the timeout")
        .expect("the remote endpoint closes cleanly");
    wait_environment_offline(&server, "worker-a").await;
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, UNMARKED_OFFLINE_TEXT, "{:?}", results[0]);
    assert_eq!(
        results[0].3.as_ref().unwrap()["code"],
        "env_offline",
        "{:?}",
        results[0]
    );
    assert!(
        !home.worker_a().join("cleared-while-approving.txt").exists(),
        "the call must not be dispatched"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_cleared_mark_survives_default_switch_detach_and_attach() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true},
                    {"target": "worker-b", "cwd": home.worker_b()}
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
    assert!(attached.get("error").is_none(), "{attached}");
    let store_path = home.0.join("native").join("dimcode.sqlite");
    let environments = stored_session_config(&store_path, &id)["environments"].clone();
    assert_eq!(
        stored_session_config(&store_path, &id)["onDemandEnvs"],
        json!(["worker-a"])
    );
    let environments =
        serde_json::from_value::<dim_agent_runtime::SessionEnvironmentsConfig>(environments)
            .unwrap();
    server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap()
        .set_session_environments(&id, Some(environments), Some(Default::default()))
        .await
        .unwrap();
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none()
    );

    let switched = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": id, "target": "local"}),
        )
        .await;
    assert!(switched.get("error").is_none(), "{switched}");
    assert_eq!(switched["result"]["defaultEnv"], "local", "{switched}");
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none(),
        "a default switch must keep the stored marks of names listed before and after"
    );

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": id, "target": "worker-b"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let introduced = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": id,
                "target": "worker-c",
                "cwd": home.worker_b()
            }),
        )
        .await;
    assert!(introduced.get("error").is_none(), "{introduced}");
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none(),
        "detach and attach must not write other targets' marks back"
    );
    let marked_again = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": id,
                "target": "worker-b",
                "cwd": home.worker_b(),
                "onDemand": true
            }),
        )
        .await;
    assert!(marked_again.get("error").is_none(), "{marked_again}");
    assert_eq!(
        stored_session_config(&store_path, &id)["onDemandEnvs"],
        json!(["worker-b"]),
        "a marked attach must set only its own target"
    );
    let detached_again = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": id, "target": "worker-b"}),
        )
        .await;
    assert!(detached_again.get("error").is_none(), "{detached_again}");
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none(),
        "detach must drop only the removed target's mark"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;
    let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
    assert!(attached.get("error").is_none(), "{attached}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": id}))
        .await;
    let envs = state["result"]["envs"].as_array().expect("environments");
    assert_eq!(state["result"]["defaultEnv"], "local", "{state}");
    let worker = envs
        .iter()
        .find(|entry| entry["target"] == "worker-a")
        .expect("worker-a stays listed");
    assert_eq!(worker["onDemand"], false, "{state}");
    let marked: Vec<_> = envs
        .iter()
        .filter(|entry| entry["onDemand"] == true)
        .map(|entry| entry["target"].clone())
        .collect();
    assert!(marked.is_empty(), "{state}");
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none()
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_writer_does_not_fail_environment_writes() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;
    let plain = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let plain = plain["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{plain}"))
        .to_owned();
    let marked = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-b", "cwd": home.worker_b()}
                ],
                "defaultEnv": "worker-b"
            }),
        )
        .await;
    let marked = marked["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{marked}"))
        .to_owned();
    for session in [&plain, &marked] {
        let attached = client
            .rpc("session.attach", json!({"sessionId": session}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");
    }

    let store_path = home.0.join("native").join("dimcode.sqlite");
    let holder = rusqlite::Connection::open(&store_path).expect("the raw store opens");
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("the other connection holds the write lock");

    let mut plain_client = Client::connect(&server).await;
    let plain_id = plain.clone();
    let default_switch = tokio::spawn(async move {
        plain_client
            .rpc(
                "session.env.set_default",
                json!({"sessionId": plain_id, "target": "local"}),
            )
            .await
    });
    let mut marked_client = Client::connect(&server).await;
    let marked_id = marked.clone();
    let attach_cwd = home.worker_a();
    let mark_attach = tokio::spawn(async move {
        marked_client
            .rpc(
                "session.env.attach",
                json!({
                    "sessionId": marked_id,
                    "target": "worker-c",
                    "cwd": attach_cwd,
                    "onDemand": true
                }),
            )
            .await
    });

    let mut default_switch = default_switch;
    let mut mark_attach = mark_attach;
    let early = tokio::time::timeout(Duration::from_millis(250), async {
        (&mut default_switch).await.unwrap();
        (&mut mark_attach).await.unwrap();
    })
    .await;
    assert!(
        early.is_err(),
        "a request must wait for the writer instead of returning while the lock is held"
    );

    holder.execute_batch("COMMIT").expect("the writer releases");
    drop(holder);

    let (switched, attached) = tokio::join!(default_switch, mark_attach);
    let switched = switched.expect("the default-switch request finishes");
    let attached = attached.expect("the mark request finishes");
    assert!(switched.get("error").is_none(), "{switched}");
    assert_eq!(switched["result"]["defaultEnv"], "local", "{switched}");
    let plain_envs = switched["result"]["envs"].as_array().expect("environments");
    assert!(
        plain_envs
            .iter()
            .all(|entry| entry["onDemand"].as_bool() == Some(false)),
        "{switched}"
    );
    assert!(
        plain_envs.iter().any(|entry| entry["target"] == "worker-a"),
        "{switched}"
    );
    assert!(attached.get("error").is_none(), "{attached}");
    let marked_envs = attached["result"]["envs"].as_array().expect("environments");
    let marked_entries: Vec<_> = marked_envs
        .iter()
        .filter(|entry| entry["onDemand"] == true)
        .map(|entry| entry["target"].clone())
        .collect();
    assert_eq!(marked_entries, vec![json!("worker-c")], "{attached}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn member_session_inherits_the_parent_remote_environment() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.0.join("user").join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_PROJECT_RULE").unwrap();
    std::fs::write(home.local_dir().join("secret.txt"), "LOCAL_SECRET").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "REMOTE_MARKER").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_PROJECT_RULE").unwrap();
    let local_secret = home
        .local_dir()
        .join("secret.txt")
        .to_str()
        .unwrap()
        .to_owned();

    let model = TeamScriptedModel::new(
        vec![vec![
            ("read", json!({"path": "~/marker.txt"})),
            (
                "agent",
                json!({
                    "action": "request",
                    "profile": {
                        "name": "scout",
                        "description": "environment inheritance fixture",
                        "systemPrompt": "environment inheritance fixture",
                        "tools": ["read", "write", "exec"]
                    },
                    "prompt": "inspect the marker"
                }),
            ),
        ]],
        vec![vec![
            ("read", json!({"path": "~/marker.txt"})),
            ("exec", json!({"command": "cat marker.txt"})),
            ("read", json!({"path": "~/marker.txt", "env": "worker-a"})),
            ("read", json!({"path": local_secret.clone()})),
            (
                "read",
                json!({"path": local_secret.clone(), "env": "local"}),
            ),
            (
                "exec",
                json!({"command": format!("cat {local_secret}"), "env": "local"}),
            ),
        ]],
    );

    let server = launch_server_with_collaboration(&home, model.clone()).await;
    let (remote_view, remote_task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["read", "exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let remote_attached = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_eq!(
        remote_attached["result"]["defaultEnv"], "worker-a",
        "{remote_attached}"
    );
    let local_detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert!(local_detached.get("error").is_none(), "{local_detached}");

    let parent_env = client
        .rpc("session.env.get", json!({"sessionId": lead}))
        .await;
    assert_eq!(
        parent_env["result"]["defaultEnv"], "worker-a",
        "the fixture parent session must run only on worker-a: {parent_env}"
    );
    assert_eq!(
        parent_env["result"]["envs"].as_array().map(Vec::len),
        Some(1),
        "{parent_env}"
    );

    run_turn(&mut client, &lead, "delegate the marker check").await;

    let parent_results = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    assert_eq!(parent_results.len(), 2, "{parent_results:?}");
    assert!(
        !parent_results[0].1 && parent_results[0].2.contains("REMOTE_MARKER"),
        "the parent session itself reads ~/marker.txt on worker-a; the fixture environment is mounted: {:?}",
        parent_results[0]
    );
    assert!(
        !parent_results[1].1,
        "the agent request must reach a member session: {:?}",
        parent_results[1]
    );
    let delivered: Value = serde_json::from_str(&parent_results[1].2).unwrap_or_else(|error| {
        panic!(
            "the agent reply is not JSON ({error}): {:?}",
            parent_results[1]
        )
    });
    let member = delivered["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("the agent reply names no member session: {delivered}"))
        .to_owned();

    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let member_history = server
        .service::<Sessions>()
        .expect("Sessions")
        .history(HistoryRequest {
            session_id: member.clone(),
            branch_id: "main".into(),
            after: None,
            through: None,
            at_least: None,
            limit: None,
        })
        .await
        .expect("the member session history");
    let results = tool_results(&member_history.events);
    assert_eq!(results.len(), 6, "{results:?}");
    let member_env = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_eq!(
        member_env["result"]["defaultEnv"], "worker-a",
        "a member session must inherit the parent's remote environment as default; `local` means the member fell back to the App Server host. env: {member_env}; member read ~/marker.txt: {:?}; member command cat marker.txt: {:?}",
        results[0], results[1]
    );
    assert_eq!(
        member_env["result"]["envs"].as_array().map(Vec::len),
        Some(1),
        "a member session must hold exactly the parent's environment set: {member_env}"
    );
    assert_eq!(
        member_env["result"]["envs"][0]["target"], "worker-a",
        "{member_env}"
    );

    assert!(
        !results[0].1
            && results[0].2.contains("REMOTE_MARKER")
            && !results[0].2.contains("LOCAL_MARKER"),
        "a member read without an explicit env must resolve on the parent's remote environment; LOCAL_MARKER means the member read the App Server host home: {:?}",
        results[0]
    );
    assert!(
        !results[1].1
            && results[1].2.contains("REMOTE_MARKER")
            && !results[1].2.contains("LOCAL_MARKER"),
        "a member command without an explicit env must run where the parent's environment points; LOCAL_MARKER means the member ran the command in the local workspace on the App Server host: {:?}",
        results[1]
    );
    assert!(
        !results[2].1 && results[2].2.contains("REMOTE_MARKER"),
        "a member read naming the parent's remote environment must succeed: {:?}",
        results[2]
    );
    assert!(
        results[3].1
            && !results[3].2.contains("LOCAL_SECRET")
            && results[3]
                .3
                .as_ref()
                .is_some_and(|structured| structured["code"] == "outside_file_roots"),
        "a member read without an explicit env must not reach App Server host files; the parent's remote root is its only environment: {:?}",
        results[3]
    );
    assert!(
        results[4].1
            && !results[4].2.contains("LOCAL_SECRET")
            && results[4]
                .3
                .as_ref()
                .is_some_and(|structured| structured["code"] == "env_not_allowed"),
        "a member read naming `local` must be refused because the member has no local environment: {:?}",
        results[4]
    );
    assert!(
        results[5].1
            && !results[5].2.contains("LOCAL_SECRET")
            && results[5]
                .3
                .as_ref()
                .is_some_and(|structured| structured["code"] == "env_not_allowed"),
        "a member command naming `local` must be refused because the member has no local environment: {:?}",
        results[5]
    );

    let member_requests = model.member_requests();
    assert!(!member_requests.is_empty(), "member must issue a request");
    let first_member_request = &member_requests[0];
    assert!(
        last_environments_block(first_member_request)
            .contains(r#"<execution_environments default=\"worker-a\">"#),
        "new member's first request must describe worker-a: {first_member_request}"
    );
    assert!(
        first_member_request.contains("REMOTE_PROJECT_RULE")
            && !first_member_request.contains("LOCAL_PROJECT_RULE"),
        "new member's first request must load remote project instructions: {first_member_request}"
    );

    let member_idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    assert!(member_idle.get("error").is_none(), "{member_idle}");
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": lead, "branchId": "main"}),
        )
        .await;
    let disposed = remote_view.dispose();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, disposed).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, remote_task).await;
    server.shutdown();
    server.join().await.unwrap();
}

fn delivered_member(result: &(String, bool, String, Option<Value>)) -> (String, String) {
    assert!(
        !result.1,
        "the agent request must reach a member session: {result:?}"
    );
    let delivered: Value = serde_json::from_str(&result.2)
        .unwrap_or_else(|error| panic!("the agent reply is not JSON ({error}): {result:?}"));
    let agent = delivered["agentId"]
        .as_str()
        .unwrap_or_else(|| panic!("the agent reply names no member agent: {delivered}"))
        .to_owned();
    let session_id = delivered["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("the agent reply names no member session: {delivered}"))
        .to_owned();
    (agent, session_id)
}

async fn session_events(
    server: &RunningServer,
    session: &str,
) -> Vec<Arc<dim_agent_types::AgentEvent>> {
    server
        .service::<Sessions>()
        .expect("Sessions")
        .history(HistoryRequest {
            session_id: session.to_owned(),
            branch_id: "main".into(),
            after: None,
            through: None,
            at_least: None,
            limit: None,
        })
        .await
        .expect("the session history")
        .events
}

async fn member_tool_results(
    server: &RunningServer,
    member: &str,
) -> Vec<(String, bool, String, Option<Value>)> {
    let history = server
        .service::<Sessions>()
        .expect("Sessions")
        .history(HistoryRequest {
            session_id: member.to_owned(),
            branch_id: "main".into(),
            after: None,
            through: None,
            at_least: None,
            limit: None,
        })
        .await
        .expect("the member session history");
    tool_results(&history.events)
}

fn assert_environments(reply: &Value, expected: &[&str], default: &str) {
    let state = &reply["result"];
    assert_eq!(state["defaultEnv"], default, "{reply}");
    let mut actual: Vec<&str> = state["envs"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"))
        .iter()
        .map(|env| env["target"].as_str().unwrap())
        .collect();
    actual.sort_unstable();
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    assert_eq!(actual, expected, "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn member_session_follows_parent_environment_changes() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.0.join("user").join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();
    std::fs::write(home.worker_b().join("marker.txt"), "B_MARKER").unwrap();

    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "environment follow fixture",
                    "systemPrompt": "environment follow fixture",
                    "tools": ["read", "exec"]
                },
                "prompt": "first pass"
            }),
        )]],
        vec![vec![("exec", json!({"command": "cat marker.txt"}))]],
    );
    let server = launch_server_with_collaboration(&home, model.clone()).await;
    let (view_a, task_a) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let (view_b, task_b) =
        mount_remote_with_home(&server, "worker-b", vec![home.worker_b()], home.worker_b()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    {"target": "local", "cwd": home.local_dir()},
                    "worker-a"
                ],
                "defaultEnv": "worker-a",
                "tools": ["read", "exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    run_turn(&mut client, &lead, "delegate the first pass").await;
    let parent_results = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (member_agent, member) = delivered_member(parent_results.last().unwrap());
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let member_env = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&member_env, &["local", "worker-a"], "worker-a");
    let first = member_tool_results(&server, &member).await;
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(
        !first[0].1 && first[0].2.contains("A_MARKER"),
        "the member's first command must run on the parent's default worker-a environment: {:?}",
        first[0]
    );

    let attached_remote = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-b", "makeDefault": true}),
        )
        .await;
    assert!(attached_remote.get("error").is_none(), "{attached_remote}");
    let member_env = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&member_env, &["local", "worker-a", "worker-b"], "worker-b");

    let switched = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert!(switched.get("error").is_none(), "{switched}");
    let member_env = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&member_env, &["local", "worker-a", "worker-b"], "local");

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "worker-b"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let member_env = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&member_env, &["local", "worker-a"], "local");

    let before_second = model.member_requests().len();
    model.push_leader(vec![(
        "agent",
        json!({
            "action": "request",
            "agentId": member_agent,
            "sessionId": member,
            "prompt": "second pass"
        }),
    )]);
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, &lead, "delegate the second pass").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 2).await;
    let member_requests = model.member_requests();
    assert!(
        member_requests.len() > before_second,
        "expected a member request for the second pass"
    );
    let second_block = last_environments_block(&member_requests[before_second]);
    assert!(
        second_block.contains(r#"<execution_environments default=\"local\">"#)
            && !second_block.contains("worker-b"),
        "the first request of the second pass must report local as default without detached worker-b: {second_block}"
    );
    let results = member_tool_results(&server, &member).await;
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        !results[1].1
            && results[1].2.contains("LOCAL_MARKER")
            && !results[1].2.contains("A_MARKER"),
        "a member command after the parent made `local` its default must run on the parent's local environment: {:?}",
        results[1]
    );
    assert_eq!(
        results[1]
            .3
            .as_ref()
            .and_then(|structured| structured["cwd"].as_str()),
        home.local_dir().to_str(),
        "{:?}",
        results[1]
    );
    let member_events = session_events(&server, &member).await;
    let env_deliveries: Vec<_> = member_events
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                EventKind::InputMessage(data)
                    if data.blocks.iter().any(|block| matches!(
                        block,
                        InputBlock::Raw { text, .. } if text.contains("<execution_environments")
                    ))
            )
        })
        .collect();
    assert!(
        !env_deliveries.is_empty(),
        "the environment update must be delivered via InputMessage: {member_events:?}"
    );
    for delivery in env_deliveries {
        let EventKind::InputMessage(data) = &delivery.kind else {
            unreachable!();
        };
        assert!(
            data.handover.is_none() && data.mode == Some(InputMode::Append),
            "environment delivery must be a normal append: {delivery:?}"
        );
        assert!(
            member_events.iter().any(|candidate| matches!(
                &candidate.kind,
                EventKind::PromptChanged(changed) if changed.inputs.contains(&delivery.id)
            )),
            "environment delivery must belong to PromptChanged.inputs: {delivery:?}"
        );
        let consumed: Vec<u64> = member_events
            .iter()
            .filter_map(|candidate| match &candidate.kind {
                EventKind::InputConsumed(consumed) if consumed.input_id == delivery.id => {
                    Some(candidate.sequence)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            consumed.len(),
            1,
            "environment delivery must be consumed once: {delivery:?}"
        );
        assert!(
            member_events.iter().any(|candidate| matches!(
                &candidate.kind,
                EventKind::ModelStart(_) if candidate.sequence > consumed[0]
            )),
            "environment delivery must be consumed before ModelStart: {delivery:?}"
        );
    }

    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": lead, "branchId": "main"}),
        )
        .await;
    for (view, task) in [(view_a, task_a), (view_b, task_b)] {
        let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn member_environment_methods_are_read_only() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();

    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "member environment fixture",
                    "systemPrompt": "member environment fixture",
                    "tools": ["read", "exec"]
                },
                "prompt": "first pass"
            }),
        )]],
        vec![vec![("exec", json!({"command": "cat marker.txt"}))]],
    );
    let server = launch_server_with_collaboration(&home, model.clone()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["read", "exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    run_turn(&mut client, &lead, "delegate the first pass").await;
    let parent_results = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent_results.last().unwrap());
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;

    let attach = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": member, "target": "worker-a"}),
        )
        .await;
    assert_eq!(
        attach["error"]["data"]["appError"], "env_managed_by_parent",
        "{attach}"
    );
    let set_default = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": member, "target": "local"}),
        )
        .await;
    assert_eq!(
        set_default["error"]["data"]["appError"], "env_managed_by_parent",
        "{set_default}"
    );
    let detach = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": member, "target": "local"}),
        )
        .await;
    assert_eq!(
        detach["error"]["data"]["appError"], "env_managed_by_parent",
        "{detach}"
    );
    let member_env = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&member_env, &["local"], "local");

    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": lead, "branchId": "main"}),
        )
        .await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn member_environment_failures_fail_closed() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();

    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "fail closed fixture",
                    "systemPrompt": "fail closed fixture",
                    "tools": ["read", "exec"]
                },
                "prompt": "first pass"
            }),
        )]],
        vec![vec![("exec", json!({"command": "cat marker.txt"}))]],
    );
    let server = launch_server_with_collaboration(&home, model.clone()).await;
    let (view_a, task_a) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    {"target": "local", "cwd": home.local_dir()},
                    "worker-a"
                ],
                "defaultEnv": "worker-a",
                "tools": ["read", "exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    run_turn(&mut client, &lead, "delegate the first pass").await;
    let parent_results = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (member_agent, member) = delivered_member(parent_results.last().unwrap());
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let first_pass_results = member_tool_results(&server, &member).await.len();

    dim_agent_capabilities::environment::testing::invalidate(
        live_session(&server, &lead)
            .session_service::<SessionEnvironments>()
            .expect("the parent session environments")
            .as_ref(),
        "the fail closed fixture invalidated the parent environments",
    );

    let requests_before = model.member_requests().len();
    model.push_leader(vec![(
        "agent",
        json!({
            "action": "request",
            "agentId": member_agent,
            "sessionId": member,
            "prompt": "must not be delivered"
        }),
    )]);
    run_turn(&mut client, &lead, "delegate while the parent is invalid").await;
    let failed = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let delivered = failed.last().unwrap();
    assert!(
        !delivered.1,
        "the request is accepted; the member turn must fail on its own check: {delivered:?}"
    );
    wait_for_delegation_reports(&live_session(&server, &lead), 2).await;
    let reports = chain_events(&live_session(&server, &lead), "main", ..)
        .await
        .unwrap();
    let report = reports
        .iter()
        .rev()
        .find(|event| delegation_report(event))
        .expect("the failed member turn reports to its parent");
    let EventKind::InputMessage(data) = &report.kind else {
        unreachable!()
    };
    let InputBlock::Raw { text, .. } = &data.blocks[0];
    assert!(text.contains("Status: failed."), "{text}");
    assert!(text.contains("invalid"), "{text}");
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    assert_eq!(
        member_tool_results(&server, &member).await.len(),
        first_pass_results,
        "an invalid parent environment must not deliver work to the member"
    );
    assert_eq!(
        model.member_requests().len(),
        requests_before,
        "a failed member turn must not issue a model request"
    );
    let member_events = session_events(&server, &member).await;
    let outcome = member_events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::TurnEnd(data) => Some(&data.outcome),
            _ => None,
        })
        .expect("the member turn ends");
    assert!(
        matches!(outcome, TurnOutcome::Failed { error } if error.contains("invalid")),
        "the failed member turn must end failed with the parent environment reason: {outcome:?}"
    );
    let state = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert!(
        state["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("invalid"),
        "a member of an invalid parent must report it: {state}"
    );

    model.push_leader(vec![(
        "agent",
        json!({
            "action": "request",
            "profile": {
                "name": "scout-2",
                "description": "fail closed creation fixture",
                "systemPrompt": "fail closed creation fixture",
                "tools": ["read", "exec"]
            },
            "prompt": "must not create a member"
        }),
    )]);
    run_turn(
        &mut client,
        &lead,
        "create a member while the parent is invalid",
    )
    .await;
    let failed = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let refused = failed.last().unwrap();
    assert!(refused.1, "{refused:?}");
    assert_eq!(
        refused
            .3
            .as_ref()
            .and_then(|structured| structured["error"].as_str()),
        Some("member_create_failed"),
        "{refused:?}"
    );

    let restored = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": lead, "target": "worker-a"}),
        )
        .await;
    assert!(restored.get("error").is_none(), "{restored}");
    model.push_leader(vec![(
        "agent",
        json!({
            "action": "request",
            "agentId": member_agent,
            "sessionId": member,
            "prompt": "after recovery"
        }),
    )]);
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, &lead, "delegate after recovery").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 3).await;
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    let recovered = member_tool_results(&server, &member).await;
    assert_eq!(recovered.len(), 2, "{recovered:?}");
    assert!(
        !recovered[1].1 && recovered[1].2.contains("A_MARKER"),
        "a valid parent environment must resume delivery on the parent's target: {:?}",
        recovered[1]
    );

    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": lead, "branchId": "main"}),
        )
        .await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Clone, Default)]
struct SessionBuildHold {
    armed: Arc<std::sync::atomic::AtomicBool>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl rutis::Plugin for SessionBuildHold {
    type Deps = ();
    fn name(&self) -> &str {
        "SessionBuildHold"
    }
    async fn apply(&self, _: &rutis::Ctx, (): ()) -> rutis::Result {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_created_during_a_parent_switch_runs_on_the_parent_target() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_INSTRUCTION").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_INSTRUCTION").unwrap();
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "member creation race fixture",
                    "systemPrompt": "member creation race fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![vec![("exec", json!({"command": "cat marker.txt"}))]],
    );
    let held = SessionBuildHold::default();
    let server = launch_server_inner(
        &home,
        model.clone(),
        false,
        true,
        None,
        None,
        Some(held.clone()),
    )
    .await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    held.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut switch = Client::connect(&server).await;
    let (_, ()) = tokio::join!(
        run_turn(&mut client, &lead, "delegate the marker check"),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, held.entered.notified())
                .await
                .expect("the member Session build must reach the hold");
            let attached = switch
                .rpc(
                    "session.env.attach",
                    json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
                )
                .await;
            assert_environments(&attached, &["local", "worker-a"], "worker-a");
            let detached = switch
                .rpc(
                    "session.env.detach",
                    json!({"sessionId": lead, "target": "local"}),
                )
                .await;
            assert_environments(&detached, &["worker-a"], "worker-a");
            held.release.notify_one();
        }
    );
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent.last().unwrap());
    let state = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&state, &["worker-a"], "worker-a");
    let requests = model.member_requests();
    let first = requests
        .first()
        .expect("the member must issue a first model request");
    let block = last_environments_block(first);
    assert!(
        block.contains(r#"<execution_environments default=\"worker-a\">"#),
        "the first member model request must carry the parent's final environment: {first}"
    );
    assert!(
        first.contains("REMOTE_INSTRUCTION") && !first.contains("LOCAL_INSTRUCTION"),
        "the first member model request must load the parent's final project instructions: {first}"
    );
    let results = member_tool_results(&server, &member).await;
    assert!(
        !results[0].1
            && results[0].2.contains("A_MARKER")
            && !results[0].2.contains("LOCAL_MARKER"),
        "a member created while the parent switched to its remote target must run there: {results:?}"
    );
    let _ = view.dispose().await;
    let _ = task.await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_member_directly_submitted_runs_on_the_parent_and_never_rewrites_the_parent() {
    stale_member_misalignment().await;
}

async fn stale_member_misalignment() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "stale member fixture",
                    "systemPrompt": "stale member fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![],
    );
    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let agent = client.rpc("agent.list", json!({})).await["result"][0]["agentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent.last().unwrap());
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    server.unload_idle_sessions().await;
    assert!(
        !server.has_session_slot(&member),
        "the fixture member must unload before the parent switches"
    );
    let attached = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached, &["local", "worker-a"], "worker-a");
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert_environments(&detached, &["worker-a"], "worker-a");
    let _ = view.dispose().await;
    let _ = task.await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    for id in [&lead, &member] {
        let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(attached.get("error").is_none(), "{attached}");
    }
    let before = client
        .rpc("session.env.get", json!({"sessionId": lead}))
        .await;
    assert_environments(&before, &["worker-a"], "worker-a");
    model.push_member(vec![
        ("exec", json!({"command": "cat marker.txt"})),
        (
            "agent",
            json!({"action": "message", "agentId": agent, "sessionId": lead, "content": "report"}),
        ),
    ]);
    run_turn(&mut client, &member, "check the marker and report").await;
    let results = member_tool_results(&server, &member).await;
    let after = client
        .rpc("session.env.get", json!({"sessionId": lead}))
        .await;
    let stored: Value = serde_json::from_str(
        &server
            .service::<SessionStore>()
            .expect("SessionStore")
            .session_config_text(&lead)
            .await
            .unwrap()
            .expect("the parent session config"),
    )
    .unwrap();
    let _ = view.dispose().await;
    let _ = task.await;
    server.shutdown();
    server.join().await.unwrap();
    let first = results
        .first()
        .unwrap_or_else(|| panic!("the stale member turn must run: {results:?}"));
    assert!(
        !first.1 && first.2.contains("A_MARKER") && !first.2.contains("LOCAL_MARKER"),
        "a stale member turn must run on the parent's target: {results:?}"
    );
    assert_environments(&after, &["worker-a"], "worker-a");
    assert_eq!(
        stored["environments"]["defaultEnv"], "worker-a",
        "a member message must not rewrite the parent's stored environment: {stored}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_follows_a_parent_that_returns_to_the_implicit_local_environment() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "implicit local fixture",
                    "systemPrompt": "implicit local fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![],
    );
    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let attached_remote = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached_remote, &["local", "worker-a"], "worker-a");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent.last().unwrap());
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    server.unload_idle_sessions().await;
    assert!(
        !server.has_session_slot(&member),
        "the fixture member must unload before the parent switches"
    );
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "worker-a"}),
        )
        .await;
    assert_environments(&detached, &["local"], "local");
    let child = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    let _ = view.dispose().await;
    let _ = task.await;
    server.shutdown();
    server.join().await.unwrap();
    assert_environments(&child, &["local"], "local");
    assert_eq!(
        child["result"]["envs"][0]["cwd"], detached["result"]["envs"][0]["cwd"],
        "a member of an implicit local parent must use that parent's local working directory: parent {detached}, member {child}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_parent_environments_leave_no_temporary_agent() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "invalid parent fixture",
                    "tools": ["read"]
                },
                "prompt": "inspect"
            }),
        )]],
        vec![],
    );
    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["read", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    dim_agent_capabilities::environment::testing::invalidate(
        live_session(&server, &lead)
            .session_service::<SessionEnvironments>()
            .expect("the parent session environments")
            .as_ref(),
        "the invalid parent fixture",
    );
    run_turn(&mut client, &lead, "delegate while the parent is invalid").await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    assert!(
        parent[0].1 && parent[0].2.contains("execution environments"),
        "member creation must fail on the parent's environments: {parent:?}"
    );
    let leaked: i64 = rusqlite::Connection::open(database)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agents a WHERE a.owner_session_id=?1 \
             AND NOT EXISTS (SELECT 1 FROM session_owners s WHERE s.agent_id=a.agent_id)",
            [&lead],
            |row| row.get(0),
        )
        .unwrap();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        leaked, 0,
        "a refused member creation must not leave a temporary Agent behind"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_directly_submitted_after_a_restart_runs_on_the_parent_without_attaching_it() {
    run_member_restart(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database"]
async fn member_directly_submitted_after_a_restart_runs_on_the_parent_on_postgres() {
    let url = std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
        .expect("DIM_TEST_POSTGRES_URL_FILE must name a disposable PostgreSQL database");
    run_member_restart(Some(PathBuf::from(url))).await;
}

async fn run_member_restart(postgres: Option<PathBuf>) {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_INSTRUCTION").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_INSTRUCTION").unwrap();
    let database = home.0.join("sessions.sqlite");

    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "deleted local directory fixture",
                    "systemPrompt": "deleted local directory fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![],
    );
    let server =
        launch_stored_server(&home, model.clone(), database.clone(), postgres.clone()).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (member_agent, member) = delivered_member(parent.last().unwrap());
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    server.unload_idle_sessions().await;
    assert!(!server.has_session_slot(&member));

    let attached_remote = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert!(attached_remote.get("error").is_none(), "{attached_remote}");
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let requests_before = model.member_requests().len();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let deleted_local = home.0.join("deleted-member-local");
    set_session_cwd(&database, postgres.as_deref(), &member, &deleted_local).await;

    let server =
        launch_stored_server(&home, model.clone(), database.clone(), postgres.clone()).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let attached = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    assert!(
        !server.has_session_slot(&lead),
        "the fixture must leave the parent unloaded"
    );
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, &member, "check the marker").await;
    let results = member_tool_results(&server, &member).await;
    let first = results
        .first()
        .unwrap_or_else(|| panic!("the member turn must run: {results:?}"));
    assert!(
        !first.1 && first.2.contains("A_MARKER") && !first.2.contains("LOCAL_MARKER"),
        "a member submitted without its parent loaded must run on the parent's target: {results:?}"
    );
    assert!(
        !server.has_session_slot(&lead),
        "the member turn must not load the parent"
    );
    let requests = model.member_requests();
    let restored = requests
        .get(requests_before)
        .unwrap_or_else(|| panic!("the restored member must issue a request: {requests:?}"));
    let block = last_environments_block(restored);
    assert!(
        block.contains(r#"<execution_environments default=\"worker-a\">"#),
        "a restored member must be prompted with the parent's target: {restored}"
    );
    assert!(
        restored.contains("worker-a/AGENTS.md") && restored.contains("REMOTE_INSTRUCTION"),
        "a restored member must load the parent's project instructions: {restored}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_stored_server(&home, model.clone(), database, postgres).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    assert!(
        !server.has_session_slot(&member),
        "the member must stay unloaded before parent re-delegation"
    );
    model.push_leader(vec![(
        "agent",
        json!({
            "action": "request",
            "agentId": member_agent,
            "sessionId": member,
            "prompt": "after restart"
        }),
    )]);
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, &lead, "delegate after restart").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 2).await;
    let results = member_tool_results(&server, &member).await;
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        !results[1].1
            && results[1].2.contains("A_MARKER")
            && !results[1].2.contains("LOCAL_MARKER"),
        "an unloaded member re-delegated by its parent after restart must run on the parent's target: {:?}",
        results[1]
    );
    let member_env = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&member_env, &["worker-a"], "worker-a");
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": lead, "branchId": "main"}),
        )
        .await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

async fn set_session_cwd(database: &Path, postgres: Option<&Path>, session: &str, cwd: &Path) {
    let cwd = cwd.to_string_lossy().into_owned();
    match postgres {
        None => {
            rusqlite::Connection::open(database)
                .unwrap()
                .execute(
                    "UPDATE agent_sessions SET config = json_set(config, '$.cwd', ?2) \
                     WHERE session_id = ?1",
                    rusqlite::params![session, cwd],
                )
                .unwrap();
        }
        Some(url_file) => {
            let url = std::fs::read_to_string(url_file).unwrap();
            let (client, connection) = tokio_postgres::connect(url.trim(), tokio_postgres::NoTls)
                .await
                .unwrap();
            tokio::spawn(async move {
                let _ = connection.await;
            });
            client
                .execute(
                    "UPDATE agent_sessions SET config = jsonb_set(config::jsonb, '{cwd}', to_jsonb($2::text))::text \
                     WHERE session_id = $1",
                    &[&session, &cwd],
                )
                .await
                .unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_of_a_closed_parent_runs_on_the_parent_target() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "closed parent fixture",
                    "systemPrompt": "closed parent fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![],
    );
    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let attached_remote = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached_remote, &["local", "worker-a"], "worker-a");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent.last().unwrap());
    server
        .close_session(&lead)
        .await
        .expect("the parent session closes");
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, &member, "check the marker").await;
    let results = member_tool_results(&server, &member).await;
    let first = results
        .first()
        .unwrap_or_else(|| panic!("the member turn must run: {results:?}"));
    assert!(
        !first.1 && first.2.contains("A_MARKER") && !first.2.contains("LOCAL_MARKER"),
        "a member of a closed parent must run on the parent's stored target: {results:?}"
    );
    let _ = view.dispose().await;
    let _ = task.await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_of_a_closed_local_parent_runs_like_main() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "closed local parent fixture",
                    "systemPrompt": "closed local parent fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![],
    );
    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent.last().unwrap());
    server
        .close_session(&lead)
        .await
        .expect("the parent session closes");
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, &member, "check the marker").await;
    let results = member_tool_results(&server, &member).await;
    let first = results
        .first()
        .unwrap_or_else(|| panic!("the member turn must run: {results:?}"));
    assert!(
        !first.1 && first.2.contains("LOCAL_MARKER"),
        "a member of a pure local parent must keep working after the parent closes: {results:?}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupt_parent_environments_fail_the_member_turn_without_running_tools() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "corrupt parent fixture",
                    "systemPrompt": "corrupt parent fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![],
    );
    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let attached_remote = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached_remote, &["local", "worker-a"], "worker-a");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent.last().unwrap());
    let turn_starts_before = session_events(&server, &member)
        .await
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    server.unload_idle_sessions().await;
    assert!(!server.has_session_slot(&member));
    let requests_before = model.member_requests().len();
    let _ = view.dispose().await;
    let _ = task.await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET config = json_set(config, '$.environments', json(?2)) \
             WHERE session_id = ?1",
            rusqlite::params![&lead, r#"{"envs":{},"defaultEnv":"worker-a"}"#],
        )
        .unwrap();

    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let attached = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(
        attached.get("error").is_none(),
        "a member with an unreadable parent environment must still open for its failure: {attached}"
    );
    assert!(
        !server.has_session_slot(&lead),
        "the parent must stay unloaded"
    );
    run_turn(&mut client, &member, "check the marker").await;
    let member_events = session_events(&server, &member).await;
    let outcome = member_events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::TurnEnd(data) => Some(&data.outcome),
            _ => None,
        })
        .expect("the member turn ends");
    assert!(
        matches!(outcome, TurnOutcome::Failed { error } if error.contains("invalid")),
        "a member of a corrupt parent must fail its turn: {outcome:?}"
    );
    let turn_starts_after = member_events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    let turn_ends_after = member_events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnEnd(_)))
        .count();
    assert_eq!(
        turn_starts_after,
        turn_starts_before + 1,
        "a failed turn on an invalid parent environment must not reopen new turns: {member_events:?}"
    );
    assert_eq!(
        turn_ends_after, turn_starts_after,
        "every turn must settle once: {member_events:?}"
    );
    assert_eq!(
        model.member_requests().len(),
        requests_before,
        "a member of a corrupt parent must not issue a model request"
    );
    assert!(
        member_tool_results(&server, &member).await.is_empty(),
        "a member turn with unreadable parent environments must not run tools"
    );
    let state = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    let message = state["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("invalid"),
        "a member with unreadable parent environments must report it: {state}"
    );
    let _ = view.dispose().await;
    let _ = task.await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn member_of_a_pure_local_parent_keeps_the_stored_and_prompted_contract() {
    run_pure_local_member(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database"]
async fn member_of_a_pure_local_parent_keeps_the_stored_and_prompted_contract_on_postgres() {
    let url = std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
        .expect("DIM_TEST_POSTGRES_URL_FILE must name a disposable PostgreSQL database");
    run_pure_local_member(Some(PathBuf::from(url))).await;
}

async fn run_pure_local_member(postgres: Option<PathBuf>) {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_INSTRUCTION").unwrap();
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "pure local fixture",
                    "systemPrompt": "pure local fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![vec![("exec", json!({"command": "cat marker.txt"}))]],
    );
    let server = match postgres {
        Some(url) => {
            launch_stored_server(
                &home,
                model.clone(),
                home.0.join("pure-local.sqlite"),
                Some(url),
            )
            .await
        }
        None => launch_server_with_collaboration(&home, model.clone()).await,
    };
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent.last().unwrap());
    let store = server.service::<SessionStore>().expect("SessionStore");
    let raw_before = store
        .session_config_text(&member)
        .await
        .unwrap()
        .expect("the member session config");
    let attached_member = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(attached_member.get("error").is_none(), "{attached_member}");
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, &member, "second pure local turn").await;
    let stored: Value = serde_json::from_str(&raw_before).unwrap();
    assert_eq!(
        stored["cwd"],
        Value::String(home.local_dir().to_string_lossy().into_owned())
    );
    assert!(
        stored.get("environments").is_none() || stored["environments"].is_null(),
        "a member of a pure local parent must not store environments: {stored}"
    );
    let reply = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_eq!(reply["result"]["defaultEnv"], "local", "{reply}");
    assert_eq!(reply["result"]["version"], 0, "{reply}");
    assert_eq!(
        reply["result"]["envs"].as_array().map(Vec::len),
        Some(1),
        "{reply}"
    );
    assert_eq!(reply["result"]["envs"][0]["target"], "local", "{reply}");
    assert_eq!(
        reply["result"]["envs"][0]["cwd"],
        Value::String(home.local_dir().to_string_lossy().into_owned()),
        "{reply}"
    );
    assert_eq!(reply["result"]["envs"][0]["online"], true, "{reply}");
    let events = session_events(&server, &member).await;
    let configure: Vec<&str> = events
        .iter()
        .map(|event| event.kind.key())
        .filter(|key| key.starts_with("prompt/configure"))
        .collect();
    assert!(
        configure.is_empty(),
        "a pure local member must record no prompt configure controls: {configure:?}"
    );
    let requests = model.member_requests();
    let first = requests.first().expect("the member must issue a request");
    assert!(
        !first.contains("<execution_environments"),
        "a pure local member must prompt without an environment block: {first}"
    );
    assert!(first.contains("LOCAL_INSTRUCTION"), "{first}");
    assert!(!first.contains("worker-a"), "{first}");
    let raw_after = store
        .session_config_text(&member)
        .await
        .unwrap()
        .expect("the member session config");
    assert_eq!(
        raw_after, raw_before,
        "a pure local member must not rewrite its stored configuration"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn store_environments_service_keeps_its_published_calls_and_leaves_cwd() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(vec![], vec![]);
    let server = launch_stored_server(&home, model, database, None).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let sid = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let store = server.service::<SessionStore>().expect("SessionStore");
    store
        .set_session_environments(&sid, None, None)
        .await
        .unwrap();
    let cleared: Value = serde_json::from_str(
        &store
            .session_config_text(&sid)
            .await
            .unwrap()
            .expect("the session config"),
    )
    .unwrap();
    assert_eq!(
        cleared["cwd"],
        Value::String(home.local_dir().to_string_lossy().into_owned()),
        "the published call must leave the working directory alone: {cleared}"
    );
    assert!(
        cleared.get("environments").is_none() || cleared["environments"].is_null(),
        "the published call must clear environments: {cleared}"
    );
    let environments = dim_agent_runtime::SessionEnvironmentsConfig {
        envs: [(
            "local".to_owned(),
            dim_agent_runtime::SessionEnvEntry {
                cwd: home.worker_a().to_string_lossy().into_owned(),
            },
        )]
        .into(),
        default_env: "local".to_owned(),
    };
    store
        .set_session_environments(&sid, Some(environments), None)
        .await
        .unwrap();
    let written: Value = serde_json::from_str(
        &store
            .session_config_text(&sid)
            .await
            .unwrap()
            .expect("the session config"),
    )
    .unwrap();
    assert_eq!(
        written["environments"]["envs"]["local"]["cwd"],
        home.worker_a().to_string_lossy().as_ref(),
        "{written}"
    );
    assert_eq!(
        written["cwd"],
        Value::String(home.local_dir().to_string_lossy().into_owned()),
        "the published call must not move the working directory: {written}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

fn set_member_relation(database: &Path, member: &str, leader: Option<&str>) {
    rusqlite::Connection::open(database)
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET leader_session_id = ?2 WHERE session_id = ?1",
            rusqlite::params![member, leader],
        )
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_relation_read_failure_refuses_to_open_and_never_runs_local() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "relation failure fixture",
                    "systemPrompt": "relation failure fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![],
    );
    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent.last().unwrap());
    server.shutdown();
    server.join().await.unwrap();

    set_member_relation(&database, &member, None);

    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let mut client = Client::connect(&server).await;
    dim_app_server::storage::fail_creation_record(&member);
    let attached = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(
        attached.get("error").is_some(),
        "a member whose relation cannot be read must not open: {attached}"
    );
    assert!(
        !server.has_session_slot(&lead),
        "the relation failure must not load the parent"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_hosted_member_without_a_local_parent_runs_on_its_own_configuration() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "remote hosted fixture",
                    "systemPrompt": "remote hosted fixture",
                    "tools": ["exec"]
                },
                "prompt": "inspect the marker"
            }),
        )]],
        vec![],
    );
    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent.last().unwrap());
    server.shutdown();
    server.join().await.unwrap();

    set_member_relation(&database, &member, None);

    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let attached = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(
        attached.get("error").is_none(),
        "a hosted member without a local parent must open: {attached}"
    );
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, &member, "check the marker").await;
    let results = member_tool_results(&server, &member).await;
    let first = results.first().expect("the hosted member turn must run");
    assert!(
        !first.1 && first.2.contains("LOCAL_MARKER"),
        "a hosted member runs on its own stored environments: {results:?}"
    );
    assert!(
        !server.has_session_slot(&lead),
        "a hosted member must not load a parent"
    );
    let attach = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": member, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attach, &["local", "worker-a"], "worker-a");
    let switch = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": member, "target": "local"}),
        )
        .await;
    assert_environments(&switch, &["local", "worker-a"], "local");
    let detach = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": member, "target": "worker-a"}),
        )
        .await;
    assert_environments(&detach, &["local"], "local");
    assert!(
        !server.has_session_slot(&lead),
        "modifying a remote-hosted member's environments must not load a parent"
    );
    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

async fn wait_for_member_approval(server: &RunningServer, leader: &str) {
    let session = live_session(server, leader);
    tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            let events = chain_events(&session, "main", ..).await.unwrap();
            let seen = events.iter().any(|event| {
                matches!(&event.kind, EventKind::InputMessage(data)
                    if data.blocks.iter().any(|block| matches!(block,
                        InputBlock::Raw { text, .. } if text.contains("<dim-agent-approval>"))))
            });
            if seen {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the member approval must reach the parent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_approval_after_target_detach_is_rejected_and_the_turn_continues_elsewhere() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();
    let model = TeamScriptedModel::new(
        vec![
            vec![(
                "agent",
                json!({
                    "action": "request",
                    "profile": {
                        "name": "scout",
                        "description": "approval detach fixture",
                        "systemPrompt": "approval detach fixture",
                        "tools": ["exec", "read"]
                    },
                    "prompt": "check the marker"
                }),
            )],
            vec![],
        ],
        vec![
            vec![("exec", json!({"command": "cat marker.txt"}))],
            vec![("read", json!({"path": "marker.txt"}))],
        ],
    );
    let server = launch_server_with_collaboration(&home, model.clone()).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent", "member_approval_allow", "member_approval_reject"],
                "permissionPolicy": {
                    "preset": "workspace-write",
                    "allowedTools": ["agent"]
                }
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let remote_attached = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&remote_attached, &["local", "worker-a"], "worker-a");
    run_turn(&mut client, &lead, "delegate the marker check").await;
    wait_for_member_approval(&server, &lead).await;
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !model.member_approval_waiting() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let requests = model.leader_requests();
        panic!(
            "the parent model must wait on the member approval; leader requests: {}; last: {}",
            requests.len(),
            requests.last().map(String::as_str).unwrap_or("none")
        )
    });
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "worker-a"}),
        )
        .await;
    assert_environments(&detached, &["local"], "local");
    model.release_member_approval();
    let approval = client
        .next_notice(|notice| {
            notice["method"] == "approval.request"
                && notice["params"]["call"]["name"] == "member_approval_allow"
        })
        .await;
    assert_eq!(
        approval["params"]["env"], "worker-a",
        "leader approval must still display the member's locked worker-a target after detach: {approval}"
    );
    let request_id = approval["params"]["requestId"]
        .as_str()
        .unwrap_or_else(|| panic!("{approval}"))
        .to_owned();
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": lead,
                "branchId": "main",
                "requestId": request_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let parent = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let delivered = parent
        .iter()
        .rev()
        .find(|result| result.2.contains("\"status\":\"running\""))
        .expect("the agent request must reach the member");
    let (_, member) = delivered_member(delivered);
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    let results = member_tool_results(&server, &member).await;
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        results[0].1 && results[0].2.contains("is not allowed in this session"),
        "an approval that outlives its target must be rejected: {:?}",
        results[0]
    );
    assert!(
        !results[0].2.contains("A_MARKER") && !results[0].2.contains("LOCAL_MARKER"),
        "the rejected call must not run anywhere: {:?}",
        results[0]
    );
    assert!(
        !results[1].1 && results[1].2.contains("LOCAL_MARKER"),
        "the member's next step must run on the new environment: {:?}",
        results[1]
    );
    let _ = view.dispose().await;
    let _ = task.await;
    server.shutdown();
    server.join().await.unwrap();
}

fn last_environments_block(request: &str) -> &str {
    let start = request
        .rfind("<execution_environments")
        .unwrap_or_else(|| panic!("expected an execution_environments block: {request}"));
    let rest = &request[start..];
    match rest.find("</execution_environments>") {
        Some(end) => &rest[..end + "</execution_environments>".len()],
        None => rest,
    }
}

async fn persisted_team_fixture(
    home: &Home,
    count: usize,
) -> (Arc<TeamScriptedModel>, String, Vec<String>) {
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "REMOTE_MARKER").unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(vec![], vec![]);
    let server = launch_stored_server(home, model.clone(), database, None).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["read", "exec", "agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let reply = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let mut members = Vec::new();
    for index in 1..=count {
        model.push_leader(vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": format!("scout-{index}"),
                    "description": "scout",
                    "systemPrompt": "scout",
                    "tools": ["read", "exec"]
                },
                "prompt": format!("do job {index}")
            }),
        )]);
        run_turn(&mut client, &lead, "delegate").await;
        wait_for_delegation_reports(&live_session(&server, &lead), index).await;
        let reply = client
            .rpc(
                "session.idle",
                json!({"sessionId": lead, "branchId": "main"}),
            )
            .await;
        assert!(reply.get("error").is_none(), "{reply}");
        let results = tool_results(
            &chain_events(&live_session(&server, &lead), "main", ..)
                .await
                .unwrap(),
        );
        assert_eq!(results.len(), index, "{results:?}");
        let (_, member) = delivered_member(results.last().unwrap());
        assert!(!members.contains(&member));
        members.push(member);
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    (model, lead, members)
}

async fn attach_remote_only_parent(
    server: &RunningServer,
    lead: &str,
    member: &str,
    attach_member: bool,
) -> Client {
    let mut client = Client::connect(server).await;
    let reply = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let reply = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&reply, &["local", "worker-a"], "worker-a");
    let reply = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert_environments(&reply, &["worker-a"], "worker-a");
    if attach_member {
        let reply = client
            .rpc("session.attach", json!({"sessionId": member}))
            .await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    client
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sibling_members_restored_before_parent_share_subsequent_parent_switches() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 2).await;
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_INSTRUCTION").unwrap();
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    for id in [&members[0], &members[1], &lead] {
        assert!(!server.has_session_slot(&lead));
        let reply = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let attached = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached, &["local", "worker-a"], "worker-a");
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert_environments(&detached, &["worker-a"], "worker-a");
    for id in &members {
        let reply = client
            .rpc("session.env.get", json!({"sessionId": id}))
            .await;
        assert_environments(&reply, &["worker-a"], "worker-a");
        let requests_before = model.member_requests().len();
        model.push_member(vec![
            ("exec", json!({"command": "cat marker.txt"})),
            ("read", json!({"path": "marker.txt"})),
        ]);
        run_turn(&mut client, id, "check the marker").await;
        let tools = member_tool_results(&server, id).await;
        assert!(tools.len() >= 2, "{tools:?}");
        for tool in &tools[tools.len() - 2..] {
            assert!(
                !tool.1 && tool.2.contains("REMOTE_MARKER") && !tool.2.contains("LOCAL_MARKER"),
                "both restored siblings must run on the parent's switched target: {tool:?}"
            );
        }
        let requests = model.member_requests();
        let request = &requests[requests_before];
        let block = last_environments_block(request);
        assert!(
            block.contains(r#"<execution_environments default=\"worker-a\">"#),
            "sibling prompt must reflect the parent's switched target: {request}"
        );
        assert!(
            request.contains("REMOTE_INSTRUCTION"),
            "sibling prompt must include the parent target's project instructions: {request}"
        );
    }
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_service_set_is_rejected_and_leaves_parent_environments_intact() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = attach_remote_only_parent(&server, &lead, member, true).await;
    let before = client
        .rpc("session.env.get", json!({"sessionId": lead}))
        .await;
    let local_config = json!({
        "envs": {"local": {"cwd": home.local_dir()}},
        "defaultEnv": "local"
    });
    let result = server
        .service::<Sessions>()
        .unwrap()
        .call(dim_app_server::CallRequest::session(
            member,
            "sessionEnvironments",
            "set",
            vec![local_config.clone()],
        ))
        .await;
    match result {
        Err(dim_app_server::SessionsError::Routed {
            owner_code, data, ..
        }) => {
            assert_eq!(owner_code.as_deref(), Some("invalid"), "{data:?}");
            let error: dim_agent_capabilities::environment::SessionEnvError =
                serde_json::from_value(*data.expect("routed SessionEnvError payload"))
                    .expect("decode SessionEnvError");
            assert!(
                matches!(
                    error,
                    dim_agent_capabilities::environment::SessionEnvError::Invalid { .. }
                ),
                "{error:?}"
            );
        }
        other => panic!(
            "direct sessionEnvironments.set on a member must return SessionEnvError::Invalid: {other:?}"
        ),
    }
    let after = client
        .rpc("session.env.get", json!({"sessionId": lead}))
        .await;
    assert_environments(&after, &["worker-a"], "worker-a");
    assert_eq!(after["result"]["version"], before["result"]["version"]);
    model.push_leader(vec![
        ("exec", json!({"command": "cat marker.txt"})),
        ("read", json!({"path": "marker.txt"})),
    ]);
    run_turn(&mut client, &lead, "check the parent marker").await;
    let parent_tools = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    assert!(parent_tools.len() >= 2, "{parent_tools:?}");
    for tool in &parent_tools[parent_tools.len() - 2..] {
        assert!(
            !tool.1 && tool.2.contains("REMOTE_MARKER") && !tool.2.contains("LOCAL_MARKER"),
            "parent tools must stay on worker-a after rejected member set: {tool:?}"
        );
    }
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, member, "check the member marker").await;
    let member_tools = member_tool_results(&server, member).await;
    let last_member = member_tools.last().expect("member tool result");
    assert!(
        !last_member.1
            && last_member.2.contains("REMOTE_MARKER")
            && !last_member.2.contains("LOCAL_MARKER"),
        "member tools must stay on worker-a after rejected member set: {last_member:?}"
    );
    let parent_set = server
        .service::<Sessions>()
        .unwrap()
        .call(dim_app_server::CallRequest::session(
            &lead,
            "sessionEnvironments",
            "set",
            vec![local_config],
        ))
        .await;
    assert!(
        parent_set.is_ok(),
        "sessionEnvironments.set on the parent session must keep working: {parent_set:?}"
    );
    let updated = client
        .rpc("session.env.get", json!({"sessionId": lead}))
        .await;
    assert_environments(&updated, &["local"], "local");
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_restored_while_target_is_offline_refreshes_prompt_after_reconnect() {
    use dim_agent_capabilities::prompt::sources::{ENVIRONMENT, PROJECT_INSTRUCTIONS};

    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let database = home.0.join("sessions.sqlite");
    std::fs::write(
        home.worker_a().join("AGENTS.md"),
        "RECONNECTED_PROJECT_RULE",
    )
    .unwrap();
    {
        let setup = launch_stored_server(&home, model.clone(), database.clone(), None).await;
        let (view, task) =
            mount_remote_with_home(&setup, "worker-a", vec![home.worker_a()], home.worker_a())
                .await;
        let client = attach_remote_only_parent(&setup, &lead, member, false).await;
        drop(client);
        let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
        setup.shutdown();
        setup.join().await.unwrap();
    }

    let server = launch_server_with_prompt_check(
        &home,
        model.clone(),
        false,
        true,
        Some(database),
        None,
        None,
        Some(Duration::from_millis(100)),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let reply = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_eq!(state["result"]["envs"][0]["online"], false, "{state}");

    let reconnect_cutoff = session_events(&server, member)
        .await
        .last()
        .unwrap()
        .sequence;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let state = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_eq!(state["result"]["envs"][0]["online"], true, "{state}");
    model.push_member(vec![
        ("exec", json!({"command": "cat marker.txt"})),
        ("read", json!({"path": "marker.txt"})),
    ]);
    run_turn(
        &mut client,
        member,
        "check tools immediately after reconnect",
    )
    .await;
    let tools = member_tool_results(&server, member).await;
    assert!(tools.len() >= 2, "{tools:?}");
    for tool in &tools[tools.len() - 2..] {
        assert!(
            !tool.1 && tool.2.contains("REMOTE_MARKER") && !tool.2.contains("LOCAL_MARKER"),
            "reconnected member tools must run on worker-a immediately: {tool:?}"
        );
    }
    wait_for_prompt_change_applied(
        &server,
        member,
        reconnect_cutoff,
        ENVIRONMENT,
        r#"id="worker-a" status="online" default="true""#,
    )
    .await;
    wait_for_prompt_change_applied(
        &server,
        member,
        reconnect_cutoff,
        PROJECT_INSTRUCTIONS,
        "RECONNECTED_PROJECT_RULE",
    )
    .await;
    let before = model.member_requests().len();
    run_turn(
        &mut client,
        member,
        "check prompt after reconnect periodic check",
    )
    .await;
    let requests = model.member_requests();
    let request = &requests[before];
    let block = last_environments_block(request);
    assert!(
        block.contains(r#"id=\"worker-a\" status=\"online\" default=\"true\""#)
            && !block.contains(r#"status=\"offline\""#),
        "request after reconnect periodic check must report worker-a online: {block}"
    );
    assert!(
        request.contains("RECONNECTED_PROJECT_RULE"),
        "request after reconnect periodic check must include remote project instructions: {request}"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    let remount_cutoff = session_events(&server, member)
        .await
        .last()
        .unwrap()
        .sequence;
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOUNTED_PROJECT_RULE").unwrap();
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let state = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_eq!(state["result"]["envs"][0]["online"], true, "{state}");
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, member, "check tool immediately after remount").await;
    let tools = member_tool_results(&server, member).await;
    let last_tool = tools.last().expect("remount tool result");
    assert!(
        !last_tool.1
            && last_tool.2.contains("REMOTE_MARKER")
            && !last_tool.2.contains("LOCAL_MARKER"),
        "remounted member tool must run on worker-a immediately: {last_tool:?}"
    );
    wait_for_prompt_change_applied(
        &server,
        member,
        remount_cutoff,
        PROJECT_INSTRUCTIONS,
        "REMOUNTED_PROJECT_RULE",
    )
    .await;
    let before_remount = model.member_requests().len();
    run_turn(&mut client, member, "check after same-name remount").await;
    let requests: Vec<String> = model
        .captured
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .collect();
    let remounted = &requests[before_remount];
    assert!(
        last_environments_block(remounted)
            .contains(r#"id=\"worker-a\" status=\"online\" default=\"true\""#),
        "request after same-name remount periodic check must report worker-a online: {remounted}"
    );
    let latest_rule = remounted
        .rsplit_once(r#"<dim-rule source=\"dim/instructions/project\""#)
        .expect("project rule after remount")
        .1
        .split_once("</dim-rule>")
        .expect("closed project rule")
        .0;
    assert!(
        latest_rule.contains("REMOUNTED_PROJECT_RULE"),
        "request after same-name remount periodic check must reload project instructions: {latest_rule}"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn cancelled_member_restore_does_not_replace_invalid_parent_with_member_local_config() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let database = home.0.join("sessions.sqlite");
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET config = json_set(config, '$.environments', json(?2)) \
             WHERE session_id = ?1",
            rusqlite::params![&lead, r#"{"envs":{},"defaultEnv":"worker-a"}"#],
        )
        .unwrap();
    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let services = server.service::<Sessions>().unwrap();
    let resolver = server
        .service::<dim_agent_capabilities::environment::SessionEnvironmentResolver>()
        .unwrap();
    assert!(resolver.state_for(member).is_none());
    {
        let mut first = Box::pin(services.call(dim_app_server::CallRequest::session(
            member,
            "sessionEnvironments",
            "get",
            vec![],
        )));
        tokio::time::timeout(
            WAIT_TIMEOUT,
            std::future::poll_fn(|cx| {
                let polled = first.as_mut().poll(cx);
                if resolver.state_for(member).is_some() {
                    std::task::Poll::Ready(())
                } else {
                    assert!(polled.is_pending());
                    std::task::Poll::Pending
                }
            }),
        )
        .await
        .expect("cancelled restore must register the parent state before timeout");
    }
    let mut client = Client::connect(&server).await;
    let reply = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert!(
        state["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("invalid"),
        "cancelled restore must preserve the invalid parent state: {state}"
    );
    let requests_before = model.member_requests().len();
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, member, "check the marker").await;
    let events = session_events(&server, member).await;
    let outcome = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::TurnEnd(data) => Some(&data.outcome),
            _ => None,
        })
        .expect("member turn must end");
    assert!(
        matches!(outcome, TurnOutcome::Failed { error } if error.contains("invalid")),
        "member turn with invalid parent must fail closed: {outcome:?}"
    );
    assert_eq!(model.member_requests().len(), requests_before);
    assert!(member_tool_results(&server, member).await.is_empty());
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undecodable_parent_config_refuses_member_attach_without_fallback() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let database = home.0.join("sessions.sqlite");
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET config = json_set(config, '$.environments', 'wrong type') \
             WHERE session_id = ?1",
            [&lead],
        )
        .unwrap();
    let server = launch_stored_server(&home, model, database, None).await;
    let mut client = Client::connect(&server).await;
    let reply = client
        .rpc("session.attach", json!({"sessionId": members[0]}))
        .await;
    assert!(
        reply.get("error").is_some(),
        "undecodable parent config must refuse member attach: {reply}"
    );
    assert!(!server.has_session_slot(&lead));
    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Default)]
struct GatedScriptedModel {
    captured: Mutex<Vec<String>>,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl ModelDriver for GatedScriptedModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let first = {
            let mut requests = self.captured.lock().unwrap();
            requests.push(serde_json::to_string(&*request).unwrap());
            requests.len() == 1
        };
        Box::pin(async move {
            let batch = if first {
                self.entered.notify_one();
                tokio::select! {
                    _ = self.release.notified() => Some(vec![("exec".to_owned(), json!({"command": "cat marker.txt"}))]),
                    _ = cancel.cancelled() => return Err(HostError::Cancelled("stopped".into())),
                }
            } else {
                None
            };
            Ok(Box::pin(futures_util::stream::iter(scripted_chunks(batch))) as ModelStream)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parent_switch_during_member_inference_routes_new_tool_calls_to_new_default() {
    let home = Home::new();
    let (_, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_ONLY_RULE").unwrap();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_ONLY_RULE").unwrap();
    let model = Arc::new(GatedScriptedModel::default());
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = attach_remote_only_parent(&server, &lead, member, true).await;
    let submit = client
        .rpc(
            "session.submit",
            json!({"sessionId": member, "branchId": "main", "text": "look at marker"}),
        )
        .await;
    assert!(submit.get("error").is_none(), "{submit}");
    tokio::time::timeout(WAIT_TIMEOUT, model.entered.notified())
        .await
        .expect("member inference must start");
    let reply = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "local", "cwd": home.local_dir(), "makeDefault": true}),
        )
        .await;
    assert_environments(&reply, &["local", "worker-a"], "local");
    let reply = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "worker-a"}),
        )
        .await;
    assert_environments(&reply, &["local"], "local");
    model.release.notify_one();
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    let results = member_tool_results(&server, member).await;
    let requests = model.captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[0].contains("REMOTE_ONLY_RULE") && !requests[0].contains("LOCAL_ONLY_RULE"),
        "{}",
        requests[0]
    );
    assert!(requests[1].contains("LOCAL_ONLY_RULE"), "{}", requests[1]);
    let last = results.last().expect("member tool result");
    assert!(
        !last.1 && last.2.contains("LOCAL_MARKER") && !last.2.contains("REMOTE_MARKER"),
        "{last:?}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_environment_handover_survives_stop_and_restart_without_duplication() {
    let home = Home::new();
    let (_, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    std::fs::write(home.worker_a().join("AGENTS.md"), "DELIVERY_RULE").unwrap();
    let model = Arc::new(GatedScriptedModel::default());
    let database = home.0.join("sessions.sqlite");
    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut first = Client::connect(&server).await;
    for id in [&lead, member] {
        let reply = first.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let mut client = attach_remote_only_parent(&server, &lead, member, false).await;
    let submit = client
        .rpc(
            "session.submit",
            json!({"sessionId": member, "branchId": "main", "text": "original-input-token"}),
        )
        .await;
    assert!(submit.get("error").is_none(), "{submit}");
    tokio::time::timeout(WAIT_TIMEOUT, model.entered.notified())
        .await
        .expect("member model request must start");
    let line = json!({"sessionId": member, "branchId": "main"});
    for method in ["session.stop", "session.idle"] {
        let reply = client.rpc(method, line.clone()).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    drop(first);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let reply = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    run_turn(&mut client, member, "new-input-token").await;
    let events = session_events(&server, member).await;
    let mut rule_deliveries = 0;
    let mut env_deliveries = 0;
    for event in &events {
        if let EventKind::InputMessage(data) = &event.kind {
            let has_rule = data.blocks.iter().any(|block| {
                matches!(block, InputBlock::Raw { text, .. } if text.contains("DELIVERY_RULE"))
            });
            let has_env = data.blocks.iter().any(|block| {
                matches!(block, InputBlock::Raw { text, .. } if text.contains("<execution_environments"))
            });
            if has_rule || has_env {
                assert!(
                    data.handover.is_none() && data.mode == Some(InputMode::Append),
                    "environment delivery must be a normal append: {event:?}"
                );
                let consumed: Vec<u64> = events
                    .iter()
                    .filter_map(|candidate| match &candidate.kind {
                        EventKind::InputConsumed(consumed) if consumed.input_id == event.id => {
                            Some(candidate.sequence)
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(consumed.len(), 1, "consumed {consumed:?}");
                assert!(
                    events.iter().any(|candidate| matches!(
                        &candidate.kind,
                        EventKind::ModelStart(_) if candidate.sequence > consumed[0]
                    )),
                    "environment delivery must be consumed before ModelStart: {event:?}"
                );
                assert!(events.iter().any(|candidate| {
                    matches!(
                        &candidate.kind,
                        EventKind::PromptChanged(changed) if changed.inputs.contains(&event.id)
                    )
                }));
                if has_rule {
                    rule_deliveries += 1;
                }
                if has_env {
                    env_deliveries += 1;
                }
            }
        }
    }
    let requests = model.captured.lock().unwrap().clone();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(rule_deliveries, 1);
    assert_eq!(env_deliveries, 2);
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.matches("DELIVERY_RULE").count(), 1);
        assert_eq!(request.matches("original-input-token").count(), 1);
    }
    assert_eq!(requests[1].matches("new-input-token").count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_parent_and_member_restore_share_one_environment_state() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_INSTRUCTION").unwrap();
    let database = home.0.join("sessions.sqlite");

    let held = SessionBuildHold::default();
    let server = launch_server_inner(
        &home,
        model.clone(),
        false,
        true,
        Some(database.clone()),
        None,
        Some(held.clone()),
    )
    .await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut lead_client = Client::connect(&server).await;
    let mut member_client = Client::connect(&server).await;
    held.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    let (lead_attach, member_attach) = tokio::join!(
        lead_client.rpc("session.attach", json!({"sessionId": lead})),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, held.entered.notified())
                .await
                .expect("parent restore must reach the build hold");
            let reply = member_client
                .rpc("session.attach", json!({"sessionId": member}))
                .await;
            held.release.notify_one();
            reply
        }
    );
    assert!(lead_attach.get("error").is_none(), "{lead_attach}");
    assert!(member_attach.get("error").is_none(), "{member_attach}");
    let attached = lead_client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached, &["local", "worker-a"], "worker-a");
    let detached = lead_client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert_environments(&detached, &["worker-a"], "worker-a");
    let member_env = member_client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&member_env, &["worker-a"], "worker-a");
    let requests_before = model.member_requests().len();
    model.push_member(vec![
        ("exec", json!({"command": "cat marker.txt"})),
        ("read", json!({"path": "marker.txt"})),
    ]);
    run_turn(&mut member_client, member, "check after concurrent restore").await;
    let tools = member_tool_results(&server, member).await;
    assert!(tools.len() >= 2, "{tools:?}");
    for tool in &tools[tools.len() - 2..] {
        assert!(
            !tool.1 && tool.2.contains("REMOTE_MARKER") && !tool.2.contains("LOCAL_MARKER"),
            "concurrently restored member must follow parent switch: {tool:?}"
        );
    }
    let requests = model.member_requests();
    let request = &requests[requests_before];
    assert!(
        last_environments_block(request)
            .contains(r#"<execution_environments default=\"worker-a\">"#)
            && request.contains("REMOTE_INSTRUCTION"),
        "{request}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    drop(lead_client);
    drop(member_client);
    server.shutdown();
    server.join().await.unwrap();

    let held = SessionBuildHold::default();
    let server = launch_server_inner(
        &home,
        model.clone(),
        false,
        true,
        Some(database),
        None,
        Some(held.clone()),
    )
    .await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut lead_client = Client::connect(&server).await;
    let mut member_client = Client::connect(&server).await;
    held.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    let (member_attach, lead_attach) = tokio::join!(
        member_client.rpc("session.attach", json!({"sessionId": member})),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, held.entered.notified())
                .await
                .expect("member restore must reach the build hold");
            let reply = lead_client
                .rpc("session.attach", json!({"sessionId": lead}))
                .await;
            held.release.notify_one();
            reply
        }
    );
    assert!(member_attach.get("error").is_none(), "{member_attach}");
    assert!(lead_attach.get("error").is_none(), "{lead_attach}");
    let attached = lead_client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "local", "cwd": home.local_dir(), "makeDefault": true}),
        )
        .await;
    assert_environments(&attached, &["local", "worker-a"], "local");
    let detached = lead_client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "worker-a"}),
        )
        .await;
    assert_environments(&detached, &["local"], "local");
    let member_env = member_client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&member_env, &["local"], "local");
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut member_client, member, "check back on local").await;
    let tools = member_tool_results(&server, member).await;
    let last = tools.last().expect("member tool result");
    assert!(
        !last.1 && last.2.contains("LOCAL_MARKER") && !last.2.contains("REMOTE_MARKER"),
        "{last:?}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sibling_restored_after_parent_idle_unload_shares_state_with_live_sibling() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 2).await;
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_INSTRUCTION").unwrap();
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    for id in [&lead, &members[0]] {
        let reply = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": lead, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    let detached = client
        .rpc("session.detach", json!({"sessionId": lead}))
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    wait_until_unloaded(&server, &lead).await;
    assert!(
        server.has_session_slot(&members[0]),
        "attached sibling must stay loaded"
    );
    assert!(
        !server.has_session_slot(&members[1]),
        "second sibling must stay unloaded until attached"
    );
    let reply = client
        .rpc("session.attach", json!({"sessionId": members[1]}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    assert!(
        !server.has_session_slot(&lead),
        "restoring the second sibling must not load the parent"
    );
    let reply = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let attached = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached, &["local", "worker-a"], "worker-a");
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert_environments(&detached, &["worker-a"], "worker-a");
    let resolver = server
        .service::<dim_agent_capabilities::environment::SessionEnvironmentResolver>()
        .unwrap();
    for id in &members {
        let env = client
            .rpc("session.env.get", json!({"sessionId": id}))
            .await;
        assert_environments(&env, &["worker-a"], "worker-a");
        let requests_before = model.member_requests().len();
        model.push_member(vec![
            ("exec", json!({"command": "cat marker.txt"})),
            ("read", json!({"path": "marker.txt"})),
        ]);
        run_turn(&mut client, id, "check after parent idle unload").await;
        let tools = member_tool_results(&server, id).await;
        assert!(tools.len() >= 2, "{tools:?}");
        for tool in &tools[tools.len() - 2..] {
            assert!(
                !tool.1 && tool.2.contains("REMOTE_MARKER") && !tool.2.contains("LOCAL_MARKER"),
                "both siblings must share the parent's switched target after parent idle unload: {tool:?}"
            );
        }
        let requests = model.member_requests();
        let request = &requests[requests_before];
        assert!(
            last_environments_block(request)
                .contains(r#"<execution_environments default=\"worker-a\">"#)
                && request.contains("REMOTE_INSTRUCTION"),
            "{request}"
        );
    }
    for id in [&lead, &members[0], &members[1]] {
        let reply = client
            .rpc("session.idle", json!({"sessionId": id, "branchId": "main"}))
            .await;
        assert!(reply.get("error").is_none(), "{reply}");
        let reply = client.rpc("session.detach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    for id in [&lead, &members[0], &members[1]] {
        wait_until_unloaded(&server, id).await;
    }
    assert!(resolver.state_for(&lead).is_none());
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

async fn wait_until_unloaded(server: &RunningServer, session_id: &str) {
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while server.has_session_slot(session_id) {
            server.unload_idle_sessions().await;
            if !server.has_session_slot(session_id) {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("session {session_id} must unload while idle"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_refresh_during_preparation_returns_unchanged_after_parent_switch() {
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;

    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_REFRESH_RULE").unwrap();
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut submitter = Client::connect(&server).await;
    let reply = submitter
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let mut refresh = attach_remote_only_parent(&server, &lead, member, true).await;
    let before = model.member_requests().len();
    let mut held = hold_first_preparation(member, "main");
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    let ((), ()) = tokio::join!(
        run_turn(&mut submitter, member, "refresh during preparation"),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, held.arrived())
                .await
                .expect("member preparation must reach the hold");
            let updated = tokio::time::timeout(
                WAIT_TIMEOUT,
                refresh.rpc(
                    "session.prompt.refresh",
                    json!({"sessionId": member, "branchId": "main"}),
                ),
            )
            .await;
            held.release();
            let updated = updated.expect("concurrent refresh must complete during preparation");
            assert_eq!(updated["result"]["outcome"], "unchanged", "{updated}");
        }
    );
    let requests = model.member_requests();
    let tools = member_tool_results(&server, member).await;
    let events = session_events(&server, member).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();

    let tool = tools.last().expect("member command");
    assert!(
        !tool.1 && tool.2.contains("REMOTE_MARKER") && !tool.2.contains("LOCAL_MARKER"),
        "{tool:?}"
    );
    assert!(requests.len() > before, "no member request");
    let first = &requests[before];
    assert!(
        first.contains("REMOTE_REFRESH_RULE")
            && last_environments_block(first)
                .contains(r#"<execution_environments default=\"worker-a\">"#),
        "{first}"
    );
    let mut saw_rule = false;
    let mut saw_env = false;
    for event in &events {
        if let EventKind::InputMessage(data) = &event.kind {
            let has_rule = data.blocks.iter().any(|block| {
                matches!(block, InputBlock::Raw { text, .. } if text.contains("REMOTE_REFRESH_RULE"))
            });
            let has_env = data.blocks.iter().any(|block| {
                matches!(block, InputBlock::Raw { text, .. } if text.contains("<execution_environments"))
            });
            if has_rule || has_env {
                assert!(data.handover.is_none(), "expected normal append: {event:?}");
                saw_rule |= has_rule;
                saw_env |= has_env;
                let consumed = events
                    .iter()
                    .filter(|candidate| {
                        matches!(
                            &candidate.kind,
                            EventKind::InputConsumed(consumed) if consumed.input_id == event.id
                        )
                    })
                    .count();
                assert_eq!(
                    consumed, 1,
                    "prompt delivery {} must be consumed exactly once",
                    event.id
                );
            }
        }
    }
    assert!(
        saw_rule && saw_env,
        "expected rule and environment deliveries"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_periodic_prompt_check_during_preparation_applies_on_next_step() {
    use dim_agent_capabilities::prompt::sources::PROJECT_INSTRUCTIONS;
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;

    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let database = home.0.join("sessions.sqlite");
    {
        let setup = launch_stored_server(&home, model.clone(), database.clone(), None).await;
        let (view, task) =
            mount_remote_with_home(&setup, "worker-a", vec![home.worker_a()], home.worker_a())
                .await;
        let client = attach_remote_only_parent(&setup, &lead, member, false).await;
        drop(client);
        let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
        setup.shutdown();
        setup.join().await.unwrap();
    }
    let server = launch_server_with_prompt_check(
        &home,
        model.clone(),
        false,
        true,
        Some(database),
        None,
        None,
        Some(Duration::from_millis(100)),
    )
    .await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut submitter = Client::connect(&server).await;
    for id in [&lead, member] {
        let reply = submitter
            .rpc("session.attach", json!({"sessionId": id}))
            .await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let before = model.member_requests().len();
    let mut held = hold_first_preparation(member, "main");
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    let ((), ()) = tokio::join!(
        run_turn(&mut submitter, member, "periodic check during preparation"),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, held.arrived())
                .await
                .expect("member preparation must reach the hold");
            std::fs::write(home.worker_a().join("AGENTS.md"), "PERIODIC_REMOTE_RULE").unwrap();
            let periodic_adopted = tokio::time::timeout(WAIT_TIMEOUT, async {
                loop {
                    let events = session_events(&server, member).await;
                    let inputs = events.iter().find_map(|event| match &event.kind {
                        EventKind::PromptChanged(data)
                            if data.changes.iter().any(|change| {
                                matches!(
                                    change,
                                    dim_agent_types::PromptChange::Set { entry }
                                        if entry.source == PROJECT_INSTRUCTIONS
                                            && entry.body.contains("PERIODIC_REMOTE_RULE")
                                )
                            }) =>
                        {
                            Some(data.inputs.clone())
                        }
                        _ => None,
                    });
                    if let Some(inputs) = inputs
                        && !inputs.is_empty()
                        && inputs.iter().all(|id| {
                            events.iter().any(|event| {
                                matches!(
                                    &event.kind,
                                    EventKind::InputApplied(applied) if applied.input_id == *id
                                )
                            })
                        })
                    {
                        return;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await;
            held.release();
            periodic_adopted.expect("periodic prompt check must adopt remote project instructions");
        }
    );
    let requests = model
        .captured
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .collect::<Vec<_>>();
    let tools = member_tool_results(&server, member).await;
    let events = session_events(&server, member).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();

    let tool = tools.last().expect("member command");
    assert!(
        !tool.1 && tool.2.contains("REMOTE_MARKER") && !tool.2.contains("LOCAL_MARKER"),
        "{tool:?}"
    );
    assert_eq!(requests.len() - before, 2, "expected two model steps");
    assert!(
        last_environments_block(&requests[before])
            .contains(r#"<execution_environments default=\"worker-a\">"#),
        "{}",
        requests[before]
    );
    let rule_counts: Vec<usize> = requests[before..]
        .iter()
        .map(|request| request.matches("PERIODIC_REMOTE_RULE").count())
        .collect();
    assert_eq!(
        rule_counts,
        vec![0, 1],
        "requests: {:?}",
        &requests[before..]
    );
    let mut saw_rule = false;
    let mut saw_env = false;
    for event in &events {
        if let EventKind::InputMessage(data) = &event.kind {
            let has_rule = data.blocks.iter().any(|block| {
                matches!(block, InputBlock::Raw { text, .. } if text.contains("PERIODIC_REMOTE_RULE"))
            });
            let has_env = data.blocks.iter().any(|block| {
                matches!(block, InputBlock::Raw { text, .. } if text.contains("<execution_environments"))
            });
            if has_rule || has_env {
                assert!(data.handover.is_none(), "expected normal append: {event:?}");
                saw_rule |= has_rule;
                saw_env |= has_env;
                let consumed = events
                    .iter()
                    .filter(|candidate| {
                        matches!(
                            &candidate.kind,
                            EventKind::InputConsumed(consumed) if consumed.input_id == event.id
                        )
                    })
                    .count();
                assert_eq!(
                    consumed, 1,
                    "prompt delivery {} must be consumed exactly once",
                    event.id
                );
            }
        }
    }
    assert!(
        saw_rule && saw_env,
        "expected normal append rule and environment deliveries"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parent_switch_refreshing_member_retries_when_superseded_by_member_refresh() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let path = home.worker_a().join("AGENTS.md");
    std::fs::write(&path, "SUPERSEDED_BEFORE_RULE").unwrap();
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (backing, gate) = mount_gated_remote(&server, "worker-a", home.worker_a(), 2).await;
    let mut client = Client::connect(&server).await;
    let mut refresh = Client::connect(&server).await;
    for id in [&lead, member] {
        let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(attached.get("error").is_none(), "{attached}");
    }
    let attached_refresh = refresh
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(
        attached_refresh.get("error").is_none(),
        "{attached_refresh}"
    );

    let (attached_remote, ()) = tokio::join!(
        client.rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        ),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, gate.arrived())
                .await
                .expect("member adoption paused on its first remote AGENTS.md read");
            std::fs::write(&path, "SUPERSEDED_AFTER_RULE").unwrap();
            let reply = tokio::time::timeout(
                WAIT_TIMEOUT,
                refresh.rpc(
                    "session.prompt.refresh",
                    json!({"sessionId": member, "branchId": "main"}),
                ),
            )
            .await
            .expect("concurrent member refresh completed");
            let adopted = reply["result"]["outcome"] == "adopted";
            let superseded = reply["error"]["code"] == -32000
                && reply["error"]["data"]["appError"] == "configuration_superseded";
            assert!(
                adopted || superseded,
                "concurrent member refresh must either be adopted or superseded by the parent retry: {reply}"
            );
            gate.release();
        }
    );
    assert!(
        attached_remote.get("error").is_none(),
        "parent attach must not fail when member adoption is superseded: {attached_remote}"
    );
    let before = model.member_requests().len();
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(
        &mut client,
        member,
        "check prompt after superseded member refresh",
    )
    .await;
    let requests: Vec<String> = model
        .captured
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .collect();
    let events = session_events(&server, member).await;
    let tools = tool_results(&events);
    backing.dispose().await;
    server.shutdown();
    server.join().await.unwrap();

    let tool = tools.last().expect("member command");
    assert!(!tool.1 && tool.2.contains("REMOTE_MARKER"), "{tool:?}");
    let first = &requests[before];
    assert!(
        last_environments_block(first).contains(r#"<execution_environments default=\"worker-a\">"#),
        "{first}"
    );
    let latest = first
        .rsplit_once(r#"<dim-rule source=\"dim/instructions/project\""#)
        .expect("project rule")
        .1
        .split_once("</dim-rule>")
        .expect("closed rule")
        .0;
    assert!(
        latest.contains("SUPERSEDED_AFTER_RULE") && !latest.contains("SUPERSEDED_BEFORE_RULE"),
        "last project rule: {latest}"
    );
    let newer_deliveries: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                EventKind::InputMessage(data)
                    if data.blocks.iter().any(|block| matches!(
                        block,
                        InputBlock::Raw { text, .. } if text.contains("SUPERSEDED_AFTER_RULE")
                    ))
            )
        })
        .collect();
    assert_eq!(newer_deliveries.len(), 1, "{newer_deliveries:?}");
    let consumed = events
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                EventKind::InputConsumed(data) if data.input_id == newer_deliveries[0].id
            )
        })
        .count();
    assert_eq!(consumed, 1, "newer rule must be consumed once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_of_implicit_local_parent_keeps_refresh_at_next_step() {
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;

    let home = Home::new();
    let (model, _, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let mut client = Client::connect(&server).await;
    let mut refresh = Client::connect(&server).await;
    for connection in [&mut client, &mut refresh] {
        let attached = connection
            .rpc("session.attach", json!({"sessionId": member}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");
    }
    let before = model.member_requests().len();
    let mut held = hold_first_preparation(member, "main");
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    let ((), ()) = tokio::join!(
        run_turn(&mut client, member, "no environment switch"),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, held.arrived())
                .await
                .unwrap();
            std::fs::write(
                home.local_dir().join("AGENTS.md"),
                "LOCAL_REFRESH_NEXT_STEP",
            )
            .unwrap();
            let reply = tokio::time::timeout(
                WAIT_TIMEOUT,
                refresh.rpc(
                    "session.prompt.refresh",
                    json!({"sessionId": member, "branchId": "main"}),
                ),
            )
            .await;
            held.release();
            let reply = reply.expect("local refresh completed");
            assert_eq!(reply["result"]["outcome"], "adopted", "{reply}");
        }
    );
    let requests = model
        .captured
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .collect::<Vec<_>>();
    let tools = member_tool_results(&server, member).await;
    server.shutdown();
    server.join().await.unwrap();

    let tool = tools.last().expect("member command");
    assert!(!tool.1 && tool.2.contains("LOCAL_MARKER"), "{tool:?}");
    let counts = requests[before..]
        .iter()
        .map(|request| request.matches("LOCAL_REFRESH_NEXT_STEP").count())
        .collect::<Vec<_>>();
    assert_eq!(counts, vec![0, 1], "implicit local refresh timing changed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_follows_parent_on_demand_environment_mark() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let database = home.0.join("sessions.sqlite");
    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let mut client = Client::connect(&server).await;
    for id in [&lead, member] {
        let reply = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let attached = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": lead,
                "target": "worker-a",
                "cwd": home.worker_a(),
                "makeDefault": true,
                "onDemand": true
            }),
        )
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");

    let member_env = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_eq!(
        member_env["result"]["defaultEnv"], "worker-a",
        "{member_env}"
    );
    assert_eq!(
        member_env["result"]["envs"].as_array().map(Vec::len),
        Some(1),
        "{member_env}"
    );
    assert_eq!(member_env["result"]["envs"][0]["target"], "worker-a");
    assert_eq!(member_env["result"]["envs"][0]["onDemand"], true);
    assert_eq!(member_env["result"]["envs"][0]["online"], false);

    let before = model.member_requests().len();
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, member, "on-demand target prompt").await;
    let requests = model
        .captured
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .collect::<Vec<_>>();
    let tools = member_tool_results(&server, member).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let first = &requests[before];
    let env_block = last_environments_block(first);
    assert!(
        env_block.contains(r#"<execution_environments default=\"worker-a\">"#)
            && env_block.contains(r#"status=\"not_started\""#)
            && !env_block.contains(r#"status=\"offline\""#),
        "{env_block}"
    );
    let tool = tools.last().expect("member command refusal");
    assert!(tool.1 && tool.2 == ON_DEMAND_NOT_SENT_TEXT, "{tool:?}");

    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let mut client = Client::connect(&server).await;
    let reply = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let restarted_env = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_eq!(
        restarted_env["result"]["defaultEnv"], "worker-a",
        "{restarted_env}"
    );
    assert_eq!(restarted_env["result"]["envs"][0]["onDemand"], true);
    assert_eq!(restarted_env["result"]["envs"][0]["online"], false);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_reopened_after_idle_unload_gets_switched_parent_prompt_in_first_request() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_IDLE_RULE").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_IDLE_RULE").unwrap();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    for id in [&lead, member] {
        let reply = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    let detached = client
        .rpc("session.detach", json!({"sessionId": member}))
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    wait_until_unloaded(&server, member).await;

    let attached_remote = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached_remote, &["local", "worker-a"], "worker-a");
    let detached_local = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert_environments(&detached_local, &["worker-a"], "worker-a");

    let before = model.member_requests().len();
    let reopened = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(reopened.get("error").is_none(), "{reopened}");
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, member, "check after member idle unload").await;
    let tools = member_tool_results(&server, member).await;
    let requests: Vec<String> = model
        .captured
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .collect();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();

    let tool = tools.last().expect("member command");
    assert!(
        !tool.1 && tool.2.contains("REMOTE_MARKER") && !tool.2.contains("LOCAL_MARKER"),
        "{tool:?}"
    );
    let first = &requests[before];
    assert!(
        last_environments_block(first).contains(r#"<execution_environments default=\"worker-a\">"#),
        "first request after member idle unload must describe worker-a: {first}"
    );
    let latest_rule = first
        .rsplit_once(r#"<dim-rule source=\"dim/instructions/project\""#)
        .expect("project rule after idle unload")
        .1
        .split_once("</dim-rule>")
        .expect("closed project rule")
        .0;
    assert!(
        latest_rule.contains("REMOTE_IDLE_RULE") && !latest_rule.contains("LOCAL_IDLE_RULE"),
        "first request after member idle unload must load remote project instructions: {latest_rule}"
    );
}

async fn branch_events(
    server: &RunningServer,
    session: &str,
    branch: &str,
) -> Vec<Arc<dim_agent_types::AgentEvent>> {
    server
        .service::<Sessions>()
        .expect("Sessions")
        .history(HistoryRequest {
            session_id: session.to_owned(),
            branch_id: branch.to_owned(),
            after: None,
            through: None,
            at_least: None,
            limit: None,
        })
        .await
        .expect("the branch history")
        .events
}

async fn wait_for_prompt_change_applied(
    server: &RunningServer,
    session: &str,
    after: u64,
    source: &str,
    needle: &str,
) {
    tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            let events = session_events(server, session).await;
            let inputs = events.iter().find_map(|event| match &event.kind {
                EventKind::PromptChanged(data)
                    if event.sequence > after
                        && data.changes.iter().any(|change| {
                            matches!(
                                change,
                                dim_agent_types::PromptChange::Set { entry }
                                    if entry.source == source && entry.body.contains(needle)
                            )
                        }) =>
                {
                    Some(data.inputs.clone())
                }
                _ => None,
            });
            if let Some(inputs) = inputs
                && !inputs.is_empty()
                && inputs.iter().all(|id| {
                    events.iter().any(|event| {
                        matches!(
                            &event.kind,
                            EventKind::InputApplied(applied) if applied.input_id == *id
                        )
                    })
                })
            {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for prompt source {source} containing {needle}"));
}

async fn wait_for_project_rule(server: &RunningServer, session: &str, after: u64, needle: &str) {
    let project_source = dim_agent_capabilities::prompt::sources::PROJECT_INSTRUCTIONS;
    tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            let events = session_events(server, session).await;
            if events.iter().any(|event| {
                event.sequence > after
                    && matches!(
                        &event.kind,
                        EventKind::PromptChanged(data)
                            if data.changes.iter().any(|change| matches!(
                                change,
                                dim_agent_types::PromptChange::Set { entry }
                                    if entry.source == project_source
                                        && entry.body.contains(needle)
                            ))
                    )
            }) {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("timed out waiting for the parent project rule containing {needle}")
    });
}

struct RemoteReadGate {
    arrived: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<()>>,
    reads: Arc<std::sync::atomic::AtomicUsize>,
    hold_at: Arc<std::sync::atomic::AtomicUsize>,
    enabled: Arc<std::sync::atomic::AtomicBool>,
    release: tokio::sync::watch::Sender<u64>,
}

impl RemoteReadGate {
    async fn arrived(&self) {
        let _ = self.arrived.lock().await.recv().await;
    }

    fn release(&self) {
        self.enabled
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.release.send_modify(|generation| *generation += 1);
    }

    fn hold_after(&self, passes: usize) {
        let current = self.reads.load(std::sync::atomic::Ordering::SeqCst);
        self.hold_at
            .store(current + passes + 1, std::sync::atomic::Ordering::SeqCst);
        self.enabled
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for RemoteReadGate {
    fn drop(&mut self) {
        self.release();
    }
}

struct GatedRemoteMount {
    proxy_view: FiberView,
    backing_view: FiberView,
    backing_task: tokio::task::JoinHandle<()>,
}

impl GatedRemoteMount {
    async fn dispose(self) {
        let _ = tokio::time::timeout(WAIT_TIMEOUT, self.proxy_view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, self.backing_view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, self.backing_task).await;
    }
}

async fn mount_gated_remote(
    server: &RunningServer,
    target: &'static str,
    root_dir: PathBuf,
    hold_on_agents_read: usize,
) -> (GatedRemoteMount, RemoteReadGate) {
    use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, TypeKey};
    use rutis_bridge::session::{
        HostDispatch, Reply as BridgeReply, Value as BridgeValue, host_key, settle,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let exact_agents = format!("\"{}\"", root_dir.join("AGENTS.md").display());
    let backing_name = format!("{target}-backing");
    let (backing_view, backing_task) =
        mount_remote_with_home(server, &backing_name, vec![root_dir.clone()], root_dir).await;
    let (arrived_tx, arrived_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release_tx, release_rx) = tokio::sync::watch::channel(0u64);
    let reads = Arc::new(AtomicUsize::new(0));
    let hold_at = Arc::new(AtomicUsize::new(hold_on_agents_read));
    let enabled = Arc::new(AtomicBool::new(true));

    struct GatedFsHost {
        inner: Arc<dyn HostDispatch>,
        exact_agents: String,
        hold_at: Arc<AtomicUsize>,
        reads: Arc<AtomicUsize>,
        enabled: Arc<AtomicBool>,
        arrived: tokio::sync::mpsc::UnboundedSender<()>,
        release: tokio::sync::watch::Receiver<u64>,
    }

    impl HostDispatch for GatedFsHost {
        fn methods(&self) -> Option<Value> {
            self.inner.methods()
        }

        fn invoke(&self, method: &str, args: BridgeValue) -> BridgeReply {
            let is_agents_read = method == "read"
                && args
                    .clone()
                    .json()
                    .ok()
                    .and_then(|value| serde_json::to_string(&value).ok())
                    .is_some_and(|text| text.contains(&self.exact_agents));
            if is_agents_read {
                let start = *self.release.borrow();
                let count = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
                let hold_at = self.hold_at.load(Ordering::SeqCst);
                if self.enabled.load(Ordering::SeqCst) && (hold_at == 0 || count == hold_at) {
                    let inner = self.inner.clone();
                    let method = method.to_owned();
                    let arrived = self.arrived.clone();
                    let mut release = self.release.clone();
                    return Ok(BridgeValue::cancellable_future(async move {
                        let _ = arrived.send(());
                        while *release.borrow() == start {
                            if release.changed().await.is_err() {
                                break;
                            }
                        }
                        let reply = inner.invoke(&method, args)?;
                        settle(reply).await
                    }));
                }
            }
            self.inner.invoke(method, args)
        }
    }

    struct ProxyEnvPlugin {
        target: &'static str,
        backing_name: String,
        exact_agents: String,
        hold_at: Arc<AtomicUsize>,
        reads: Arc<AtomicUsize>,
        enabled: Arc<AtomicBool>,
        arrived: tokio::sync::mpsc::UnboundedSender<()>,
        release: tokio::sync::watch::Receiver<u64>,
    }

    impl DynPlugin for ProxyEnvPlugin {
        fn name(&self) -> &str {
            "gated-remote-env"
        }

        fn injects(&self) -> Vec<TypeKey> {
            Vec::new()
        }

        fn apply<'a>(&'a self, ctx: &'a rutis::Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
            let target = self.target;
            let backing_name = self.backing_name.clone();
            let exact_agents = self.exact_agents.clone();
            let hold_at = self.hold_at.clone();
            let reads = self.reads.clone();
            let enabled = self.enabled.clone();
            let arrived = self.arrived.clone();
            let release = self.release.clone();
            Box::pin(async move {
                let backing_fs = ctx
                    .get_at::<dyn HostDispatch>(&host_key(&format!("fileStorage@{backing_name}")))
                    .expect("backing fileStorage");
                let backing_platform = ctx
                    .get_at::<dyn HostDispatch>(&host_key(&format!("hostPlatform@{backing_name}")))
                    .expect("backing hostPlatform");
                let backing_env = ctx
                    .get_at::<dyn HostDispatch>(&host_key(&format!("env@{backing_name}")))
                    .expect("backing env");
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fileStorage@{target}")),
                    Arc::new(GatedFsHost {
                        inner: backing_fs,
                        exact_agents,
                        hold_at,
                        reads,
                        enabled,
                        arrived,
                        release,
                    }),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    backing_platform,
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    backing_env,
                )?;
                Ok(Effect::Done)
            })
        }
    }

    let proxy_view = server.root().plugin(ProxyEnvPlugin {
        target,
        backing_name,
        exact_agents,
        hold_at: hold_at.clone(),
        reads: reads.clone(),
        enabled: enabled.clone(),
        arrived: arrived_tx,
        release: release_rx,
    });
    wait_fiber_active(&proxy_view).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let mount_target = MountTarget::remote(target).unwrap();
    envs.wait_target(
        &mount_target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("gated remote target mounted");
    (
        GatedRemoteMount {
            proxy_view,
            backing_view,
            backing_task,
        },
        RemoteReadGate {
            arrived: tokio::sync::Mutex::new(arrived_rx),
            reads,
            hold_at,
            enabled,
            release: release_tx,
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_implicit_local_poll_does_not_force_a_second_project_read() {
    let home = Home::new();
    let (model, _, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let server = launch_server_with_prompt_check(
        &home,
        model.clone(),
        false,
        true,
        Some(home.0.join("sessions.sqlite")),
        None,
        None,
        Some(Duration::from_millis(100)),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let attached = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let path = home.local_dir().join("AGENTS.md");
    std::fs::write(&path, "LOCAL_POLL_ALREADY_ADOPTED").unwrap();
    let through = tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            let events = session_events(&server, member).await;
            if events.iter().any(|event| {
                matches!(
                    &event.kind,
                    EventKind::InputMessage(data)
                        if data.blocks.iter().any(|block| matches!(
                            block,
                            InputBlock::Raw { text, .. }
                                if text.contains("LOCAL_POLL_ALREADY_ADOPTED")
                        ))
                ) && events.iter().any(|other| {
                    matches!(
                        &other.kind,
                        EventKind::InputApplied(data) if data.input_id == event.id
                    )
                })
            }) {
                break events.last().unwrap().sequence;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the ordinary periodic check delivered the project rule");
    let reads = dim_agent_capabilities::prompt::testing::instruction_reads(&path);
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while dim_agent_capabilities::prompt::testing::instruction_reads(&path) == reads {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("another periodic check started after adoption");
    let before = model.member_requests().len();
    run_turn(&mut client, member, "use the previously adopted rule").await;
    let events = session_events(&server, member).await;
    let after_valid = events.last().unwrap().sequence;
    let controls = events
        .iter()
        .filter(|event| {
            event.sequence > through && matches!(&event.kind, EventKind::PromptConfigureRequest(_))
        })
        .count();
    let outcome = events.iter().rev().find_map(|event| match &event.kind {
        EventKind::TurnEnd(data) if event.sequence > through => Some(&data.outcome),
        _ => None,
    });
    let requests_after_valid = model.member_requests();
    assert_eq!(
        requests_after_valid.len(),
        before + 1,
        "outcome {outcome:?}, extra configure requests {controls}"
    );
    assert!(requests_after_valid[before].contains("LOCAL_POLL_ALREADY_ADOPTED"));
    assert_eq!(controls, 0);

    std::fs::write(&path, [0xff_u8]).unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            let events = session_events(&server, member).await;
            if events.iter().any(|event| {
                event.sequence > after_valid
                    && matches!(
                        &event.kind,
                        EventKind::InputMessage(data)
                            if data.blocks.iter().any(|block| matches!(
                                block,
                                InputBlock::Raw { text, .. }
                                    if text.contains(r#"source="dim/instructions/project""#)
                                        && text.contains(r#"op="revoke""#)
                            ))
                    )
                    && events.iter().any(|other| {
                        matches!(
                            &other.kind,
                            EventKind::InputApplied(data) if data.input_id == event.id
                        )
                    })
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("periodic check must revoke adopted project rule when file becomes unreadable");
    let before_revoke = model.member_requests().len();
    run_turn(&mut client, member, "after unreadable periodic poll").await;
    let events_after_revoke = session_events(&server, member).await;
    let requests = model.member_requests();
    server.shutdown();
    server.join().await.unwrap();
    let revoked_in_timeline = events_after_revoke.iter().any(|event| {
        event.sequence > after_valid
            && matches!(
                &event.kind,
                EventKind::PromptChanged(data)
                    if data.changes.iter().any(|change| matches!(
                        change,
                        dim_agent_types::PromptChange::Revoke { source, .. }
                            if source == "dim/instructions/project"
                    ))
            )
    });
    assert!(
        revoked_in_timeline,
        "periodic check must record PromptChange::Revoke for project instructions"
    );
    assert_eq!(requests.len(), before_revoke + 1);
    assert!(
        requests[before_revoke]
            .contains(r#"source=\"dim/instructions/project\" scope=\"branch\" op=\"revoke\""#),
        "turn after unreadable periodic poll must carry project revoke: {}",
        requests[before_revoke]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_model_get_does_not_write_prompt_or_require_project_read() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let mut client = Client::connect(&server).await;
    for id in [&lead, member] {
        let reply = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let attached = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": lead,
                "target": "worker-a",
                "cwd": home.worker_a(),
                "makeDefault": true,
                "onDemand": true
            }),
        )
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let through = session_events(&server, member)
        .await
        .last()
        .unwrap()
        .sequence;
    let params = json!({"sessionId": member, "branchId": "main"});
    let first = client.rpc("session.model.get", params.clone()).await;
    assert!(first.get("error").is_none(), "{first}");
    let events = session_events(&server, member).await;
    let writes = events
        .iter()
        .filter(|event| {
            event.sequence > through
                && matches!(
                    &event.kind,
                    EventKind::PromptConfigureRequest(_)
                        | EventKind::PromptConfigureResult(_)
                        | EventKind::PromptChanged(_)
                        | EventKind::InputMessage(_)
                )
        })
        .map(|event| (event.sequence, event.kind.key()))
        .collect::<Vec<_>>();
    let local = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert!(local.get("error").is_none(), "{local}");
    std::fs::write(home.local_dir().join("AGENTS.md"), [0xff_u8]).unwrap();
    let second = client.rpc("session.model.get", params).await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        writes.is_empty() && second.get("error").is_none(),
        "first model query wrote {writes:?}, second model query returned {second}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_close_during_parent_switch_settles_without_blocking() {
    use dim_app_server::storage::timeline_testing::hold_publication;

    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    for id in [&lead, member] {
        let reply = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let mut publishing = hold_publication(member, "main", "prompt/changed");
    let (attach_reply, close_result) = tokio::join!(
        tokio::time::timeout(
            WAIT_TIMEOUT,
            client.rpc(
                "session.env.attach",
                json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
            ),
        ),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, publishing.arrived())
                .await
                .expect("member adoption reached prompt/changed publication");
            let mut closing = dim_agent_runtime::testing::hold_close(member, "main");
            let (closed, ()) = tokio::join!(
                tokio::time::timeout(WAIT_TIMEOUT, server.close_session(member)),
                async {
                    tokio::time::timeout(WAIT_TIMEOUT, closing.arrived())
                        .await
                        .expect("member entered Closing during parent switch");
                    closing.release();
                    publishing.release();
                }
            );
            closed
        }
    );
    let attach_reply = attach_reply.expect("parent attach settled while member closed");
    assert!(attach_reply.get("error").is_none(), "{attach_reply}");
    close_result
        .expect("member close settled during parent switch")
        .expect("member close succeeded");
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_member_delegation_is_not_consumed_by_the_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;

    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    for id in [&lead, member] {
        let reply = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let attached = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let parent = live_session(&server, &lead);
    let prior = tool_results(&chain_events(&parent, "main", ..).await.unwrap());
    let (agent, target) = delivered_member(prior.last().unwrap());
    assert_eq!(target, *member);
    let before = model.member_requests().len();
    let through = session_events(&server, member)
        .await
        .last()
        .unwrap()
        .sequence;
    let mut held = hold_first_preparation(member, "main");
    model.push_leader(vec![(
        "agent",
        json!({
            "action": "request",
            "agentId": agent,
            "sessionId": member,
            "prompt": "STOPPED_DELEGATION_TASK"
        }),
    )]);
    run_turn(&mut client, &lead, "delegate the task to stop").await;
    tokio::time::timeout(WAIT_TIMEOUT, held.arrived())
        .await
        .expect("member reached first preparation");
    let events = session_events(&server, member).await;
    let input = events
        .iter()
        .find(|event| {
            event.sequence > through
                && matches!(
                    &event.kind,
                    EventKind::InputMessage(data)
                        if data.blocks.iter().any(|block| matches!(
                            block,
                            InputBlock::Raw { text, .. }
                                if text.contains("STOPPED_DELEGATION_TASK")
                        ))
                )
        })
        .expect("the delegated input")
        .id
        .clone();
    let stopped = tokio::time::timeout(
        WAIT_TIMEOUT,
        client.rpc(
            "session.stop",
            json!({"sessionId": member, "branchId": "main"}),
        ),
    )
    .await;
    held.release();
    let stopped = stopped.expect("stop settled during member preparation");
    assert!(stopped.get("error").is_none(), "{stopped}");
    wait_for_delegation_reports(&parent, 2).await;
    let events = session_events(&server, member).await;
    let cutoff = events.last().unwrap().sequence;
    assert!(events.iter().any(|event| event.sequence > through
        && matches!(
            &event.kind,
            EventKind::TurnEnd(data) if matches!(&data.outcome, TurnOutcome::Cancelled { .. })
        )));
    assert_eq!(model.member_requests().len(), before);

    model.push_leader(vec![(
        "agent",
        json!({
            "action": "request",
            "agentId": agent,
            "sessionId": member,
            "prompt": "FOLLOWUP_DELEGATION_TASK"
        }),
    )]);
    run_turn(&mut client, &lead, "reuse the member for a new task").await;
    wait_for_delegation_reports(&parent, 3).await;
    let events = session_events(&server, member).await;
    let requests = model.member_requests();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();

    assert_eq!(requests.len(), before + 1);
    assert!(requests[before].contains("FOLLOWUP_DELEGATION_TASK"));
    let consumed_after_stop = events.iter().find(|event| {
        event.sequence > cutoff
            && matches!(&event.kind, EventKind::InputConsumed(data) if data.input_id == input)
    });
    assert!(
        consumed_after_stop.is_none(),
        "stopped task {input} must not be consumed again by the next turn: {consumed_after_stop:?}"
    );
}

async fn create_team_with_side_branch(
    home: &Home,
) -> (
    RunningServer,
    Arc<TeamScriptedModel>,
    Client,
    String,
    String,
    String,
    u64,
) {
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "REMOTE_MARKER").unwrap();
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "side branch team fixture",
                    "systemPrompt": "side branch team fixture",
                    "tools": ["read", "exec"]
                },
                "prompt": "seed member"
            }),
        )]],
        vec![],
    );
    let server =
        launch_stored_server(home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["read", "exec", "agent", "branch"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let lead = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &lead, "delegate seed").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let lead_idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": lead, "branchId": "main"}),
        )
        .await;
    assert!(lead_idle.get("error").is_none(), "{lead_idle}");
    let parent_results = tool_results(
        &chain_events(&live_session(&server, &lead), "main", ..)
            .await
            .unwrap(),
    );
    let (_, member) = delivered_member(parent_results.last().unwrap());
    let attached_member = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(attached_member.get("error").is_none(), "{attached_member}");
    let parent_through = session_events(&server, &lead)
        .await
        .last()
        .unwrap()
        .sequence;
    let side_created = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": lead,
                "parentBranchId": "main",
                "at": parent_through,
                "prompt": "open side branch"
            }),
        )
        .await;
    assert!(side_created.get("error").is_none(), "{side_created}");
    let side_branch = side_created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap_or_else(|| panic!("{side_created}"))
        .to_owned();
    let side_idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": lead, "branchId": side_branch}),
        )
        .await;
    assert!(side_idle.get("error").is_none(), "{side_idle}");
    let side_before = branch_events(&server, &lead, &side_branch)
        .await
        .last()
        .unwrap()
        .sequence;
    (
        server,
        model,
        client,
        lead,
        member,
        side_branch,
        side_before,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parent_superseded_and_unreadable_switch_succeed_and_refresh_all_branches_and_members() {
    let home = Home::new();
    std::fs::write(
        home.worker_a().join("AGENTS.md"),
        "PARENT_SUPERSEDED_MEMBER_RULE",
    )
    .unwrap();
    let (server, model, mut client, lead, member, side_branch, side_before) =
        create_team_with_side_branch(&home).await;
    let (backing, gate) = mount_gated_remote(&server, "worker-a", home.worker_a(), 1).await;
    let mut parent_refresh = Client::connect(&server).await;
    let attached_refresh = parent_refresh
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(
        attached_refresh.get("error").is_none(),
        "{attached_refresh}"
    );

    let (attach_reply, ()) = tokio::join!(
        client.rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        ),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, gate.arrived())
                .await
                .expect("parent root adoption paused on remote AGENTS.md read");
            let refreshed = tokio::time::timeout(
                WAIT_TIMEOUT,
                parent_refresh.rpc(
                    "session.prompt.refresh",
                    json!({"sessionId": lead, "branchId": "main"}),
                ),
            )
            .await
            .expect("concurrent parent refresh completed");
            assert_eq!(refreshed["result"]["outcome"], "adopted", "{refreshed}");
            gate.release();
        }
    );
    assert!(
        attach_reply.get("error").is_none(),
        "saved switch overlapped by prompt refresh must succeed: {attach_reply}"
    );
    assert_environments(&attach_reply, &["local", "worker-a"], "worker-a");
    let notice = tokio::time::timeout(
        WAIT_TIMEOUT,
        parent_refresh.next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["sessionId"] == lead
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["defaultEnv"] == "worker-a"
        }),
    )
    .await
    .expect("other attached client must receive SessionEnvironments notice on overlapped switch");
    assert_eq!(
        notice["params"]["data"]["version"],
        attach_reply["result"]["version"]
    );
    let side_configures: Vec<_> = branch_events(&server, &lead, &side_branch)
        .await
        .into_iter()
        .filter(|event| {
            event.sequence > side_before
                && matches!(&event.kind, EventKind::PromptConfigureRequest(_))
        })
        .collect();
    assert!(
        !side_configures.is_empty(),
        "parent non-root branch must also be refreshed after overlapped switch: {side_configures:?}"
    );
    let before = model.member_requests().len();
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client, &member, "member turn after parent superseded").await;
    let requests = model.member_requests();
    let tools = member_tool_results(&server, &member).await;
    let tool = tools.last().expect("member command");
    assert!(!tool.1 && tool.2.contains("REMOTE_MARKER"), "{tool:?}");
    let first = &requests[before];
    assert!(
        last_environments_block(first).contains(r#"<execution_environments default=\"worker-a\">"#)
            && first.contains("PARENT_SUPERSEDED_MEMBER_RULE"),
        "member must refresh with worker-a rules: {first}"
    );
    backing.dispose().await;
    server.shutdown();
    server.join().await.unwrap();

    let home2 = Home::new();
    std::fs::write(home2.worker_a().join("AGENTS.md"), "REMOTE_RULE_TO_REVOKE").unwrap();
    let (server2, model2, mut client2, lead2, member2, side2_branch, _) =
        create_team_with_side_branch(&home2).await;
    let (view2, task2) = mount_remote_with_home(
        &server2,
        "worker-a",
        vec![home2.worker_a()],
        home2.worker_a(),
    )
    .await;
    let attached2 = client2
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead2, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert!(attached2.get("error").is_none(), "{attached2}");
    let side2_before = branch_events(&server2, &lead2, &side2_branch)
        .await
        .last()
        .unwrap()
        .sequence;
    let local_agents = home2.local_dir().join("AGENTS.md");
    std::fs::write(&local_agents, [0xff_u8]).unwrap();

    let switch_reply = client2
        .rpc(
            "session.env.set_default",
            json!({"sessionId": lead2, "target": "local"}),
        )
        .await;
    assert!(
        switch_reply.get("error").is_none(),
        "switching to local with unreadable AGENTS.md must succeed: {switch_reply}"
    );
    assert_environments(&switch_reply, &["local", "worker-a"], "local");
    let side2_configures: Vec<_> = branch_events(&server2, &lead2, &side2_branch)
        .await
        .into_iter()
        .filter(|event| {
            event.sequence > side2_before
                && matches!(&event.kind, EventKind::PromptConfigureRequest(_))
        })
        .collect();
    assert!(
        !side2_configures.is_empty(),
        "parent non-root branch must refresh when local AGENTS.md is unreadable: {side2_configures:?}"
    );
    let before2 = model2.member_requests().len();
    model2.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut client2, &member2, "member turn after unreadable local").await;
    let requests2 = model2.member_requests();
    let tools2 = member_tool_results(&server2, &member2).await;
    let tool2 = tools2.last().expect("member2 command");
    assert!(!tool2.1 && tool2.2.contains("LOCAL_MARKER"), "{tool2:?}");
    let first2 = &requests2[before2];
    assert!(
        last_environments_block(first2).contains(r#"<execution_environments default=\"local\">"#),
        "member must see local environment description: {first2}"
    );
    assert!(
        first2.contains(r#"source=\"dim/instructions/project\" scope=\"branch\" op=\"revoke\""#),
        "member must revoke previous remote AGENTS.md when local AGENTS.md is unreadable: {first2}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view2.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task2).await;
    server2.shutdown();
    server2.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_parent_switch_returns_promptly_while_member_refresh_is_slow() {
    use dim_agent_capabilities::methods::SessionMethods;

    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    std::fs::write(home.worker_a().join("AGENTS.md"), "SLOW_MEMBER_RULE").unwrap();
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (backing, gate) = mount_gated_remote(&server, "worker-a", home.worker_a(), 2).await;
    let mut client = Client::connect(&server).await;
    for id in [&lead, member] {
        let reply = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let parent_session = live_session(&server, &lead);
    let methods = parent_session
        .session_service::<SessionMethods>()
        .expect("SessionMethods");
    let cancel = CancellationToken::new();
    let accepted = SessionMethods::call(
        &methods,
        "session.env.attach".into(),
        json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        None,
        cancel.clone(),
        |_| {},
    )
    .expect("attach call accepted");
    tokio::time::timeout(WAIT_TIMEOUT, gate.arrived())
        .await
        .expect("slow member refresh reached the remote AGENTS.md read");
    cancel.cancel();
    let reply = tokio::time::timeout(WAIT_TIMEOUT, accepted.reply)
        .await
        .expect("cancelled parent switch must return promptly without waiting for slow member")
        .expect("reply channel stayed open");
    let error = reply.expect_err("cancelled parent switch must return interrupted");
    assert_eq!(error.code, -32000, "{error:?}");
    assert_eq!(
        serde_json::to_value(&error.data).unwrap(),
        json!({"appError": "operation_interrupted"}),
        "{error:?}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, accepted.settled)
        .await
        .expect("cancelled parent switch must settle and release its gate while member is still blocked");
    gate.release();
    backing.dispose().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_member_remote_read_does_not_block_parent_switch_or_detach() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    std::fs::write(home.local_dir().join("AGENTS.md"), "CURRENT_LOCAL_RULE").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "STALLED_REMOTE_RULE").unwrap();
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (backing, gate) = mount_gated_remote(&server, "worker-a", home.worker_a(), 2).await;
    let mut first = Client::connect(&server).await;
    let mut other = Client::connect(&server).await;
    let reply = first
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    for id in [&lead, member] {
        let reply = other.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let before_parent_read = session_events(&server, &lead)
        .await
        .last()
        .map_or(0, |event| event.sequence);
    let mut switch = Box::pin(first.rpc(
        "session.env.attach",
        json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
    ));
    tokio::select! {
        result = &mut switch => panic!("parent returned before a blocked member read: {result}"),
        arrived = tokio::time::timeout(WAIT_TIMEOUT, gate.arrived()) => {
            arrived.expect("the member must reach remote AGENTS.md while the parent read is allowed");
        }
    }
    wait_for_project_rule(&server, &lead, before_parent_read, "STALLED_REMOTE_RULE").await;
    let mut parent_undo_hold = dim_app_server::storage::timeline_testing::hold_publication(
        &lead,
        "main",
        "prompt/configure-result",
    );
    let mut undo = Box::pin(other.rpc(
        "session.env.set_default",
        json!({"sessionId": lead, "target": "local"}),
    ));
    tokio::select! {
        result = &mut switch => {
            panic!("first switch returned before second switch acquired parent gate: {result}");
        }
        result = &mut undo => {
            panic!("second switch returned before reaching parent prompt/configure-result: {result}");
        }
        arrived = tokio::time::timeout(WAIT_TIMEOUT, parent_undo_hold.arrived()) => {
            arrived.expect("second parent switch must acquire gate while first switch is still waiting on member");
        }
    }
    parent_undo_hold.release();
    drop(parent_undo_hold);
    let (attached, switched_back) =
        tokio::time::timeout(WAIT_TIMEOUT, async { tokio::join!(switch, undo) })
            .await
            .expect("both parent switches must complete once parent hold is released");
    assert_environments(&attached, &["local", "worker-a"], "local");
    assert_environments(&switched_back, &["local", "worker-a"], "local");
    assert_eq!(
        attached["result"]["version"], switched_back["result"]["version"],
        "late first reply must reflect the current shared version: {attached} vs {switched_back}"
    );

    let before_second_parent_read = session_events(&server, &lead)
        .await
        .last()
        .map_or(0, |event| event.sequence);
    gate.hold_after(1);
    let mut switch_remote = Box::pin(other.rpc(
        "session.env.set_default",
        json!({"sessionId": lead, "target": "worker-a"}),
    ));
    tokio::select! {
        result = &mut switch_remote => panic!("parent returned before member read arrived: {result}"),
        arrived = tokio::time::timeout(WAIT_TIMEOUT, gate.arrived()) => {
            arrived.expect("second member remote AGENTS.md read must be blocked");
        }
    }
    wait_for_project_rule(
        &server,
        &lead,
        before_second_parent_read,
        "STALLED_REMOTE_RULE",
    )
    .await;
    let bounded_reply = tokio::time::timeout(WAIT_TIMEOUT, switch_remote)
        .await
        .expect("parent switch must return within the bounded member refresh deadline");
    assert_environments(&bounded_reply, &["local", "worker-a"], "worker-a");

    let before_detach_events = session_events(&server, member).await;
    let before_detach_seq = before_detach_events.last().unwrap().sequence;
    let pending_operation = before_detach_events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::PromptConfigureRequest(data) => Some(data.operation_id.clone()),
            _ => None,
        })
        .expect("member configure request was recorded before detach");
    std::fs::write(
        home.local_dir().join("AGENTS.md"),
        "LOCAL_RULE_AFTER_DETACH",
    )
    .unwrap();

    let detached = tokio::time::timeout(
        WAIT_TIMEOUT,
        other.rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "worker-a"}),
        ),
    )
    .await
    .expect("parent detach must succeed while member remote read is still held");
    assert_environments(&detached, &["local"], "local");

    gate.release();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            let events = session_events(&server, member).await;
            if events.iter().any(|event| {
                matches!(
                    &event.kind,
                    EventKind::PromptConfigureResult(data) if data.operation_id == pending_operation
                )
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("superseded remote configure must settle after release");

    let member_env = other
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&member_env, &["local"], "local");
    let before = model.member_requests().len();
    model.push_member(vec![("exec", json!({"command": "cat marker.txt"}))]);
    run_turn(&mut other, member, "verify current local target").await;
    let final_events = session_events(&server, member).await;
    let tools = tool_results(&final_events);
    assert!(
        tools
            .last()
            .is_some_and(|result| !result.1 && result.2.contains("LOCAL_MARKER")),
        "member must execute on current local target: {tools:?}"
    );
    let latest_prompt = |source: &str| {
        final_events.iter().rev().find_map(|event| {
            let EventKind::PromptChanged(data) = &event.kind else {
                return None;
            };
            data.changes.iter().rev().find_map(|change| match change {
                dim_agent_types::PromptChange::Set { entry } if entry.source == source => {
                    Some((event.sequence, Some(entry.body.clone())))
                }
                dim_agent_types::PromptChange::Revoke { source: name, .. } if name == source => {
                    Some((event.sequence, None))
                }
                _ => None,
            })
        })
    };
    let (env_seq, active_env) = latest_prompt(dim_agent_capabilities::prompt::sources::ENVIRONMENT)
        .expect("environment prompt entry");
    let active_env = active_env.expect("environment entry must be active after detach");
    assert!(
        env_seq > before_detach_seq,
        "ENVIRONMENT must be refreshed after detach: seq {env_seq} <= {before_detach_seq}"
    );
    assert!(
        !active_env.contains("worker-a")
            && active_env.contains(&home.local_dir().display().to_string()),
        "active environment must be local-only after detach: {active_env}"
    );
    let (rule_seq, active_rule) =
        latest_prompt(dim_agent_capabilities::prompt::sources::PROJECT_INSTRUCTIONS)
            .expect("project instructions entry");
    let active_rule = active_rule.expect("project instructions must be active after detach");
    assert!(
        rule_seq > before_detach_seq,
        "PROJECT_INSTRUCTIONS must be refreshed after detach: seq {rule_seq} <= {before_detach_seq}"
    );
    let request = &model.member_requests()[before];
    assert!(
        active_rule.contains("LOCAL_RULE_AFTER_DETACH")
            && request.contains("LOCAL_RULE_AFTER_DETACH")
            && !request.contains("STALLED_REMOTE_RULE"),
        "member must converge to rewritten local rule without stale remote rule: {request}"
    );

    backing.dispose().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_parent_switch_reply_returns_current_state_not_older_than_notice() {
    let home = Home::new();
    let (model, lead, members) = persisted_team_fixture(&home, 1).await;
    let member = &members[0];
    std::fs::write(home.local_dir().join("AGENTS.md"), "LATE_REPLY_LOCAL").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "LATE_REPLY_REMOTE").unwrap();
    let server =
        launch_stored_server(&home, model.clone(), home.0.join("sessions.sqlite"), None).await;
    let (backing, gate) = mount_gated_remote(&server, "worker-a", home.worker_a(), 2).await;
    let mut first = Client::connect(&server).await;
    let mut other = Client::connect(&server).await;
    let reply = first
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    for id in [&lead, member] {
        let reply = other.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(reply.get("error").is_none(), "{reply}");
    }
    let before_parent_read = session_events(&server, &lead)
        .await
        .last()
        .map_or(0, |event| event.sequence);
    let mut attach = Box::pin(first.rpc(
        "session.env.attach",
        json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
    ));
    tokio::select! {
        reply = &mut attach => panic!("no blocked read before reply: {reply}"),
        arrived = tokio::time::timeout(WAIT_TIMEOUT, gate.arrived()) => arrived.unwrap(),
    }
    wait_for_project_rule(&server, &lead, before_parent_read, "LATE_REPLY_REMOTE").await;
    let mut held = dim_app_server::storage::timeline_testing::hold_publication(
        member,
        "main",
        "prompt/configure-request",
    );
    let mut undo = Box::pin(other.rpc(
        "session.env.set_default",
        json!({"sessionId": lead, "target": "local"}),
    ));
    tokio::select! {
        reply = &mut undo => panic!("no member publication: {reply}"),
        arrived = tokio::time::timeout(WAIT_TIMEOUT, held.arrived()) => arrived.unwrap(),
    }
    let older = tokio::time::timeout(WAIT_TIMEOUT, attach).await.unwrap();
    held.release();
    drop(held);
    let newer = tokio::time::timeout(WAIT_TIMEOUT, undo).await.unwrap();

    assert_environments(&newer, &["local", "worker-a"], "local");
    assert_environments(&older, &["local", "worker-a"], "local");
    assert_eq!(older["result"]["outcome"], "adopted", "{older}");
    let seen = first
        .notices
        .iter()
        .find(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["sessionId"] == lead
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["data"]["version"] == newer["result"]["version"]
                && msg["params"]["data"]["defaultEnv"] == "local"
        })
        .expect(
            "first socket must have received the newer environment notice before its own reply",
        );
    let observed = seen["params"]["data"]["version"].as_u64().unwrap();
    let returned = older["result"]["version"].as_u64().unwrap();
    assert!(
        returned >= observed,
        "late parent reply v{returned} must not be older than notice v{observed}: {older}"
    );

    gate.release();
    backing.dispose().await;
    server.shutdown();
    server.join().await.unwrap();
}

struct MockExternalApprovalState {
    turn_started: tokio::sync::Notify,
    send_first: tokio::sync::Notify,
    recorded_envs: Mutex<Vec<String>>,
    approvals: Mutex<Vec<dim_agent_capabilities::agent_loop::external_agent::RequestApprovalReply>>,
    first_env: Option<String>,
    send_second_after_first: bool,
    hold_before_first: bool,
}

async fn mount_mock_external_approval_driver(
    server: &RunningServer,
    client: &mut Client,
    first_env: Option<String>,
    send_second_after_first: bool,
    hold_before_first: bool,
) -> (FiberView, Arc<MockExternalApprovalState>) {
    use dim_agent_capabilities::agent_loop::external_agent::{
        CommitBatchReply, CommitBatchRequest, DescribeReply, ExternalAgentError,
        ExternalApprovalDecision, ExternalStepFact, PROTOCOL_VERSION, RequestApprovalReply,
        RequestApprovalRequest, SERVICE_EXTERNAL_TURN_SINK, SessionCloseReply, TurnOutcome,
        TurnRunReply, TurnRunRequest,
    };
    use dim_agent_types::ApprovalCallData;
    use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, TypeKey};
    use rutis_bridge::session::{
        HostDispatch, Reply as BridgeReply, Value as BridgeValue, call_service, host_key,
    };

    let state = Arc::new(MockExternalApprovalState {
        turn_started: tokio::sync::Notify::new(),
        send_first: tokio::sync::Notify::new(),
        recorded_envs: Mutex::new(Vec::new()),
        approvals: Mutex::new(Vec::new()),
        first_env,
        send_second_after_first,
        hold_before_first,
    });

    struct MockDriverService {
        ctx: rutis::Ctx,
        state: Arc<MockExternalApprovalState>,
    }

    impl HostDispatch for MockDriverService {
        fn invoke(&self, method: &str, args: BridgeValue) -> BridgeReply {
            let ctx = self.ctx.clone();
            let state = self.state.clone();
            match method {
                "describe" => {
                    let reply = DescribeReply {
                        driver_id: "mock".into(),
                        display_name: "Mock Driver".into(),
                        description: "Mock external driver for environment approval tests".into(),
                        protocol_version: PROTOCOL_VERSION,
                        config_domains: Vec::new(),
                        multi_root_cwd: false,
                        subagents: false,
                        prior_history: false,
                    };
                    let value = serde_json::to_value(&reply).unwrap();
                    Ok(BridgeValue::future(async move { Ok(value.into()) }))
                }
                "sessionClose" => {
                    let value = serde_json::to_value(SessionCloseReply {}).unwrap();
                    Ok(BridgeValue::future(async move { Ok(value.into()) }))
                }
                "turnRun" => {
                    let items = args.list()?;
                    let raw = items.into_iter().next().unwrap().json()?;
                    let req: TurnRunRequest = serde_json::from_value(raw).map_err(|error| {
                        rutis_bridge::exports::failure(
                            "ExternalAgentError",
                            "invalid_input",
                            error.to_string(),
                            None,
                        )
                    })?;
                    state
                        .recorded_envs
                        .lock()
                        .unwrap()
                        .push(req.execution.env.clone());
                    Ok(BridgeValue::future(async move {
                        if state.hold_before_first {
                            state.turn_started.notify_one();
                            state.send_first.notified().await;
                        }
                        let first: RequestApprovalReply = call_service(
                            &ctx,
                            SERVICE_EXTERNAL_TURN_SINK,
                            "requestApproval",
                            (RequestApprovalRequest {
                                turn_id: req.turn_id.clone(),
                                call: ApprovalCallData {
                                    name: "shell".into(),
                                    input: serde_json::Map::from_iter([(
                                        "command".into(),
                                        json!("echo hi"),
                                    )]),
                                },
                                reason: "Run echo command".into(),
                                env: state.first_env.clone(),
                            },),
                        )
                        .await?;
                        state.approvals.lock().unwrap().push(first.clone());
                        if state.send_second_after_first
                            && first.decision == ExternalApprovalDecision::Deny
                        {
                            let second: RequestApprovalReply = call_service(
                                &ctx,
                                SERVICE_EXTERNAL_TURN_SINK,
                                "requestApproval",
                                (RequestApprovalRequest {
                                    turn_id: req.turn_id.clone(),
                                    call: ApprovalCallData {
                                        name: "shell".into(),
                                        input: serde_json::Map::from_iter([(
                                            "command".into(),
                                            json!("echo second"),
                                        )]),
                                    },
                                    reason: "Run second echo command".into(),
                                    env: None,
                                },),
                            )
                            .await?;
                            state.approvals.lock().unwrap().push(second);
                        }
                        let summary = match first.decision {
                            ExternalApprovalDecision::Allow => "approved",
                            ExternalApprovalDecision::Deny => "denied",
                        };
                        let _: CommitBatchReply = call_service(
                            &ctx,
                            SERVICE_EXTERNAL_TURN_SINK,
                            "commitBatch",
                            (CommitBatchRequest {
                                turn_id: req.turn_id.clone(),
                                events: vec![ExternalStepFact::Text {
                                    delta: format!("approval:{summary}"),
                                }],
                            },),
                        )
                        .await?;
                        let value = serde_json::to_value(TurnRunReply {
                            outcome: TurnOutcome::Completed,
                            resume_token: None,
                        })
                        .unwrap();
                        Ok(value.into())
                    }))
                }
                other => {
                    let error = ExternalAgentError::Unsupported {
                        message: format!("unknown method {other}"),
                    };
                    let data = serde_json::to_value(&error).ok();
                    Err(rutis_bridge::exports::failure(
                        "ExternalAgentError",
                        error.code(),
                        error.to_string(),
                        data,
                    ))
                }
            }
        }
    }

    struct MockDriverPlugin(Arc<MockExternalApprovalState>);

    impl DynPlugin for MockDriverPlugin {
        fn name(&self) -> &str {
            "mock-external-approval-driver"
        }

        fn injects(&self) -> Vec<TypeKey> {
            Vec::new()
        }

        fn apply<'a>(&'a self, ctx: &'a rutis::Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
            let state = self.0.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key("externalAgent@mock"),
                    Arc::new(MockDriverService {
                        ctx: ctx.clone(),
                        state,
                    }),
                )?;
                Ok(Effect::Done)
            })
        }
    }

    let plugin_view = server.root().plugin(MockDriverPlugin(state.clone()));
    tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            let list = client.rpc("agent.list", json!({})).await;
            assert!(list.get("error").is_none(), "{list}");
            if list["result"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["agentId"] == "external:mock")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("external driver published");
    (plugin_view, state)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_member_local_approval_is_denied_after_parent_detaches_local() {
    use dim_agent_capabilities::agent_loop::external_agent::ExternalApprovalDecision;

    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    let model = TeamScriptedModel::new(
        vec![
            vec![(
                "agent",
                json!({
                    "action": "request",
                    "agentId": "external:mock",
                    "prompt": "run shell"
                }),
            )],
            vec![],
        ],
        vec![],
    );
    let server = launch_server_with_collaboration(&home, model.clone()).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let (plugin_view, state) =
        mount_mock_external_approval_driver(&server, &mut client, None, true, false).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [{"target": "local", "cwd": home.local_dir()}, "worker-a"],
                "defaultEnv": "local",
                "tools": ["exec", "agent", "member_approval_allow", "member_approval_reject"],
                "permissionPolicy": {"preset": "workspace-write", "allowedTools": ["agent"]}
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let lead = created["result"]["sessionId"].as_str().unwrap().to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": lead, "branchId": "main", "text": "delegate"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !model.member_approval_waiting() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pending member approval reached parent");
    let results = tool_results(&session_events(&server, &lead).await);
    let (agent, member) = delivered_member(results.last().unwrap());
    assert_eq!(agent, "external:mock");
    assert_eq!(state.recorded_envs.lock().unwrap().as_slice(), ["local"]);

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": lead, "target": "local"}),
        )
        .await;
    assert_environments(&detached, &["worker-a"], "worker-a");
    let current = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&current, &["worker-a"], "worker-a");

    model.release_member_approval();
    let approval = client
        .next_notice(|notice| {
            notice["method"] == "approval.request"
                && notice["params"]["call"]["name"] == "member_approval_allow"
        })
        .await;
    assert_eq!(
        approval["params"]["env"], "local",
        "leader approval must display the pinned local target even after detach: {approval}"
    );
    let answer = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": lead,
                "branchId": "main",
                "requestId": approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(answer.get("error").is_none(), "{answer}");
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;

    let member_events = session_events(&server, &member).await;
    let request_event = member_events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ApprovalRequest(data) => Some(data),
            _ => None,
        })
        .expect("member approval request event");
    assert_eq!(
        request_event.env.as_deref(),
        Some("local"),
        "recorded approval request must bind the pinned execution target: {request_event:?}"
    );
    let responded_allow = member_events.iter().any(|event| {
        matches!(
            &event.kind,
            EventKind::ApprovalRespond(data)
                if data.approval_id == request_event.approval_id
                    && data.decision == dim_agent_types::ApprovalDecision::Allow
        )
    });
    assert!(
        responded_allow,
        "member timeline must preserve the user's Allow decision: {member_events:?}"
    );
    let cancelled_after_allow = member_events.iter().find_map(|event| match &event.kind {
        EventKind::ApprovalCancelled(data) if data.approval_id == request_event.approval_id => {
            Some(data.reason.as_str())
        }
        _ => None,
    });
    assert!(
        cancelled_after_allow.is_some_and(|reason| reason.contains("local")),
        "member timeline must distinguish post-Allow environment denial via ApprovalCancelled: {member_events:?}"
    );

    let approvals = state.approvals.lock().unwrap().clone();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, plugin_view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();

    assert_eq!(approvals.len(), 2, "{approvals:?}");
    for (idx, reply) in approvals.iter().enumerate() {
        assert_eq!(
            reply.decision,
            ExternalApprovalDecision::Deny,
            "approval #{idx} must be denied after local was detached: {reply:?}"
        );
        assert!(
            reply
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("local")),
            "approval #{idx} denial reason must name local: {reply:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_member_local_approval_is_allowed_after_parent_only_changes_default() {
    use dim_agent_capabilities::agent_loop::external_agent::ExternalApprovalDecision;

    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    let model = TeamScriptedModel::new(
        vec![
            vec![(
                "agent",
                json!({
                    "action": "request",
                    "agentId": "external:mock",
                    "prompt": "run shell"
                }),
            )],
            vec![],
        ],
        vec![],
    );
    let server = launch_server_with_collaboration(&home, model.clone()).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let (plugin_view, state) =
        mount_mock_external_approval_driver(&server, &mut client, None, false, true).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [{"target": "local", "cwd": home.local_dir()}, "worker-a"],
                "defaultEnv": "local",
                "tools": ["exec", "agent", "member_approval_allow", "member_approval_reject"],
                "permissionPolicy": {"preset": "workspace-write", "allowedTools": ["agent"]}
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let lead = created["result"]["sessionId"].as_str().unwrap().to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": lead, "branchId": "main", "text": "delegate"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    tokio::time::timeout(WAIT_TIMEOUT, state.turn_started.notified())
        .await
        .expect("external member turn started on local");
    let switched = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": lead, "target": "worker-a"}),
        )
        .await;
    assert_environments(&switched, &["local", "worker-a"], "worker-a");
    state.send_first.notify_one();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !model.member_approval_waiting() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pending member approval reached parent");
    let results = tool_results(&session_events(&server, &lead).await);
    let (agent, member) = delivered_member(results.last().unwrap());
    assert_eq!(agent, "external:mock");
    assert_eq!(state.recorded_envs.lock().unwrap().as_slice(), ["local"]);

    let current = client
        .rpc("session.env.get", json!({"sessionId": member}))
        .await;
    assert_environments(&current, &["local", "worker-a"], "worker-a");

    let mut member_client = Client::connect(&server).await;
    let member_attached = member_client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(member_attached.get("error").is_none(), "{member_attached}");
    let displayed_approval = member_client
        .next_notice(|notice| notice["method"] == "approval.request")
        .await;
    assert_eq!(
        displayed_approval["params"]["env"], "local",
        "displayed member approval notice must show the pinned local target after default switch: {displayed_approval}"
    );
    drop(member_client);

    model.release_member_approval();
    let approval = client
        .next_notice(|notice| {
            notice["method"] == "approval.request"
                && notice["params"]["call"]["name"] == "member_approval_allow"
        })
        .await;
    assert_eq!(
        approval["params"]["env"], "local",
        "leader approval request must carry the member's pinned local target even after parent switched default to worker-a: {approval}"
    );
    let mut late_parent = Client::connect(&server).await;
    let reattached = late_parent
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(reattached.get("error").is_none(), "{reattached}");
    let replayed = late_parent
        .next_notice(|notice| {
            notice["method"] == "approval.request"
                && notice["params"]["call"]["name"] == "member_approval_allow"
        })
        .await;
    assert_eq!(
        replayed["params"]["env"], "local",
        "replayed leader approval request must carry the pinned local target: {replayed}"
    );
    drop(late_parent);
    let detail = client
        .rpc(
            "session.collaboration.approval.get",
            json!({
                "sessionId": lead,
                "branchId": "main",
                "requestId": approval["params"]["requestId"]
            }),
        )
        .await;
    assert_eq!(detail["result"]["state"], "pending", "{detail}");
    assert_eq!(
        detail["result"]["descriptor"]["call"]["name"], "shell",
        "{detail}"
    );
    let answer = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": lead,
                "branchId": "main",
                "requestId": approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(answer.get("error").is_none(), "{answer}");
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;

    let member_events = session_events(&server, &member).await;
    let recorded_env = member_events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ApprovalRequest(data) => Some(data.env.clone()),
            _ => None,
        })
        .expect("recorded member approval request");
    assert_eq!(
        recorded_env.as_deref(),
        Some("local"),
        "recorded ApprovalRequest must bind local when driver omits env during a default switch"
    );

    let approvals = state.approvals.lock().unwrap().clone();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, plugin_view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();

    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert_eq!(
        approvals[0].decision,
        ExternalApprovalDecision::Allow,
        "local approval must still be allowed when only the default changed: {:?}",
        approvals[0]
    );
    assert_eq!(approvals[0].reason, None, "{:?}", approvals[0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fixed_and_empty_prompt_sources_omit_non_member_environments_while_members_inherit_parent()
{
    for empty_sources in [false, true] {
        let home = Home::new();
        let model = TeamScriptedModel::new(
            vec![vec![(
                "agent",
                json!({
                    "action": "request",
                    "profile": {
                        "name": "scout",
                        "description": "fixed/empty prompt assembly inheritance fixture",
                        "systemPrompt": "fixed/empty prompt assembly inheritance fixture",
                        "tools": []
                    },
                    "prompt": "check inherited environments"
                }),
            )]],
            vec![vec![]],
        );

        let mut builder = AgentBuilder::new(AgentConfig::default());
        if empty_sources {
            dim_agent_capabilities::prompt::sources::install_empty(&mut builder);
            builder.session_value(Arc::new(
                dim_agent_capabilities::permission::PermissionRules::empty(),
            ));
            defaults::install_with_prompt_capability(&mut builder, ModelProviderPlugin::new);
        } else {
            defaults::install(&mut builder);
        }
        defaults::mock_model_hosts_with_model(
            &mut builder,
            HistoryRenderer::default(),
            model.clone(),
        );
        defaults::tool_host(&mut builder, Arc::new(defaults::NoTools));
        dim_app_server::collaboration::install(&mut builder);
        let config = ServerConfig {
            unix_path: Some(home.0.join("app.sock")),
            file_roots: vec![home.0.clone()],
            ..Default::default()
        };
        let server = serve(builder, config).await.unwrap();
        let (remote_view, remote_task) =
            mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a())
                .await;
        let mut client = Client::connect(&server).await;

        let created = client
            .rpc(
                "session.create",
                json!({
                    "envs": ["worker-a"],
                    "defaultEnv": "worker-a",
                    "tools": ["agent"],
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        assert!(created.get("error").is_none(), "{created}");
        let lead = created["result"]["sessionId"].as_str().unwrap().to_owned();
        model.bind_leader(&lead);
        let attached = client
            .rpc("session.attach", json!({"sessionId": lead}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");

        let parent_env = client
            .rpc("session.env.get", json!({"sessionId": lead}))
            .await;
        assert_eq!(
            parent_env["error"]["data"]["appError"], "environments_unavailable",
            "ordinary non-member session must not provide SessionEnvironments (empty_sources={empty_sources}): {parent_env}"
        );

        run_turn(&mut client, &lead, "delegate").await;
        wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
        let results = tool_results(&session_events(&server, &lead).await);
        let (_, member) = delivered_member(results.last().unwrap());

        let member_env = client
            .rpc("session.env.get", json!({"sessionId": member}))
            .await;
        assert_environments(&member_env, &["worker-a"], "worker-a");

        drop(client);
        let _ = tokio::time::timeout(WAIT_TIMEOUT, remote_view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, remote_task).await;
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_member_approval_rejects_conflicting_target_without_prompting() {
    use dim_agent_capabilities::agent_loop::external_agent::ExternalApprovalDecision;

    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    let model = TeamScriptedModel::new(
        vec![
            vec![(
                "agent",
                json!({
                    "action": "request",
                    "agentId": "external:mock",
                    "prompt": "run shell"
                }),
            )],
            vec![],
        ],
        vec![],
    );
    let server = launch_server_with_collaboration(&home, model.clone()).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let (plugin_view, state) = mount_mock_external_approval_driver(
        &server,
        &mut client,
        Some("worker-a".into()),
        false,
        false,
    )
    .await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [{"target": "local", "cwd": home.local_dir()}, "worker-a"],
                "defaultEnv": "local",
                "tools": ["exec", "agent", "member_approval_allow", "member_approval_reject"],
                "permissionPolicy": {"preset": "workspace-write", "allowedTools": ["agent"]}
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let lead = created["result"]["sessionId"].as_str().unwrap().to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    run_turn(&mut client, &lead, "delegate").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let results = tool_results(&session_events(&server, &lead).await);
    let (agent, member) = delivered_member(results.last().unwrap());
    assert_eq!(agent, "external:mock");
    assert_eq!(state.recorded_envs.lock().unwrap().as_slice(), ["local"]);

    let member_events = session_events(&server, &member).await;
    assert!(
        member_events
            .iter()
            .all(|event| !matches!(event.kind, EventKind::ApprovalRequest(_))),
        "conflicting approval target must be denied before recording a prompt: {member_events:?}"
    );
    let approvals = state.approvals.lock().unwrap().clone();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, plugin_view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();

    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert_eq!(approvals[0].decision, ExternalApprovalDecision::Deny);
    assert!(
        approvals[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("worker-a") && reason.contains("local")),
        "conflict denial reason must name both targets: {:?}",
        approvals[0]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_attach_expected_cwd_matches_parent_default_across_residency_and_invalid_parent() {
    let home = Home::new();
    let dir_a = home.local_dir();
    let dir_b = home.0.join("local-b");
    std::fs::create_dir_all(&dir_b).unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![vec![(
            "agent",
            json!({
                "action": "request",
                "profile": {
                    "name": "scout",
                    "description": "attach expectedCwd fixture",
                    "systemPrompt": "attach expectedCwd fixture",
                    "tools": []
                },
                "prompt": "prepare member"
            }),
        )]],
        vec![vec![]],
    );

    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": dir_a,
                "tools": ["agent"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let lead = created["result"]["sessionId"].as_str().unwrap().to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &lead, "create member").await;
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let results = tool_results(&session_events(&server, &lead).await);
    let (_, member) = delivered_member(results.last().unwrap());
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;

    let moved = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "local", "cwd": dir_b}),
        )
        .await;
    assert!(moved.get("error").is_none(), "{moved}");
    assert!(
        server.has_session_slot(&member),
        "member must still be loaded for the hot attach check"
    );

    let mut probe = Client::connect(&server).await;
    let hot_a = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_a}),
        )
        .await;
    assert!(
        hot_a.get("error").is_some(),
        "loaded member attach with stale cwd A must fail: {hot_a}"
    );
    let hot_b = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_b}),
        )
        .await;
    assert!(
        hot_b.get("error").is_none(),
        "loaded member attach with parent default cwd B must succeed: {hot_b}"
    );
    assert_eq!(
        hot_b["result"]["cwd"],
        json!(dir_b),
        "loaded member attach reply must report parent default cwd B: {hot_b}"
    );
    let hot_unchecked = probe
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(
        hot_unchecked.get("error").is_none(),
        "loaded member attach without expectedCwd must succeed: {hot_unchecked}"
    );
    assert_eq!(
        hot_unchecked["result"]["cwd"],
        json!(dir_b),
        "loaded member attach without expectedCwd must report parent default cwd B: {hot_unchecked}"
    );
    let idle = probe
        .rpc(
            "session.idle",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    let detached = probe
        .rpc("session.detach", json!({"sessionId": member}))
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    drop(probe);

    wait_until_unloaded(&server, &member).await;
    assert!(
        !server.has_session_slot(&member),
        "member must unload before the idle-unloaded attach check"
    );

    let mut probe = Client::connect(&server).await;
    let cold_a = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_a}),
        )
        .await;
    assert!(
        cold_a.get("error").is_some(),
        "idle-unloaded member attach with stale cwd A must fail: {cold_a}"
    );
    assert_eq!(
        hot_a["error"], cold_a["error"],
        "hot and idle-unloaded attach errors must match for stale cwd A"
    );
    let cold_b = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_b}),
        )
        .await;
    assert!(
        cold_b.get("error").is_none(),
        "idle-unloaded member attach with parent default cwd B must succeed: {cold_b}"
    );
    assert_eq!(
        cold_b["result"]["cwd"],
        json!(dir_b),
        "idle-unloaded member attach reply must report parent default cwd B: {cold_b}"
    );
    assert_eq!(
        hot_b["result"]["cwd"], cold_b["result"]["cwd"],
        "loaded and idle-unloaded attach replies must report the same cwd"
    );
    drop(probe);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let mut probe = Client::connect(&server).await;
    let restart_a = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_a}),
        )
        .await;
    assert!(
        restart_a.get("error").is_some(),
        "restarted member attach with stale cwd A must fail: {restart_a}"
    );
    let restart_b = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_b}),
        )
        .await;
    assert!(
        restart_b.get("error").is_none(),
        "restarted member attach with parent default cwd B must succeed: {restart_b}"
    );
    assert_eq!(
        restart_b["result"]["cwd"],
        json!(dir_b),
        "restarted member attach reply must report parent default cwd B: {restart_b}"
    );
    assert_eq!(
        hot_b["result"]["cwd"], restart_b["result"]["cwd"],
        "loaded and restarted attach replies must report the same cwd"
    );
    drop(probe);
    server.shutdown();
    server.join().await.unwrap();

    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET config = json_set(config, '$.environments', json(?2)) \
             WHERE session_id = ?1",
            rusqlite::params![&lead, r#"{"envs":{},"defaultEnv":"worker-a"}"#],
        )
        .unwrap();

    let server = launch_stored_server(&home, model, database, None).await;
    let mut probe = Client::connect(&server).await;
    let invalid_cold_a = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_a}),
        )
        .await;
    assert!(
        invalid_cold_a.get("error").is_some(),
        "cold attach with invalid parent must reject expectedCwd A: {invalid_cold_a}"
    );
    let invalid_cold_b = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_b}),
        )
        .await;
    assert!(
        invalid_cold_b.get("error").is_some(),
        "cold attach with invalid parent must reject expectedCwd B: {invalid_cold_b}"
    );
    let invalid_open = probe
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(
        invalid_open.get("error").is_none(),
        "attach without expectedCwd must still open invalid-parent member: {invalid_open}"
    );
    assert!(server.has_session_slot(&member));
    let invalid_hot_a = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_a}),
        )
        .await;
    assert!(
        invalid_hot_a.get("error").is_some(),
        "hot attach with invalid parent must reject expectedCwd A: {invalid_hot_a}"
    );
    let invalid_hot_b = probe
        .rpc(
            "session.attach",
            json!({"sessionId": member, "expectedCwd": dir_b}),
        )
        .await;
    assert!(
        invalid_hot_b.get("error").is_some(),
        "hot attach with invalid parent must reject expectedCwd B: {invalid_hot_b}"
    );
    assert_eq!(
        invalid_hot_a["error"], invalid_cold_a["error"],
        "hot and cold attach errors must match for invalid parent"
    );
    drop(probe);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_approval_reports_locked_target_across_builtin_and_restarted_reuse() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("user")).unwrap();
    std::fs::write(home.local_dir().join("marker.txt"), "LOCAL_MARKER").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "A_MARKER").unwrap();
    std::fs::write(home.worker_b().join("marker.txt"), "B_MARKER").unwrap();
    let database = home.0.join("sessions.sqlite");
    let model = TeamScriptedModel::new(
        vec![
            vec![(
                "agent",
                json!({
                    "action": "request",
                    "profile": {
                        "name": "scout",
                        "description": "builtin approval target fixture",
                        "systemPrompt": "builtin approval target fixture",
                        "tools": ["exec"]
                    },
                    "prompt": "check worker-a"
                }),
            )],
            vec![],
        ],
        vec![vec![("exec", json!({"command": "cat marker.txt"}))]],
    );

    let server = launch_stored_server(&home, model.clone(), database.clone(), None).await;
    let (view_a, task_a) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "tools": ["exec", "agent", "member_approval_allow", "member_approval_reject"],
                "permissionPolicy": {"preset": "workspace-write", "allowedTools": ["agent"]}
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let lead = created["result"]["sessionId"].as_str().unwrap().to_owned();
    model.bind_leader(&lead);
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let attached_a = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-a", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached_a, &["local", "worker-a"], "worker-a");

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": lead, "branchId": "main", "text": "delegate on worker-a"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !model.member_approval_waiting() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first member approval reached parent");
    model.release_member_approval();
    let first_approval = client
        .next_notice(|notice| {
            notice["method"] == "approval.request"
                && notice["params"]["call"]["name"] == "member_approval_allow"
        })
        .await;
    assert_eq!(
        first_approval["params"]["env"], "worker-a",
        "leader approval for built-in member exec must carry worker-a: {first_approval}"
    );
    let answer = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": lead,
                "branchId": "main",
                "requestId": first_approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(answer.get("error").is_none(), "{answer}");
    wait_for_delegation_reports(&live_session(&server, &lead), 1).await;
    let results = tool_results(&session_events(&server, &lead).await);
    let delivered = results
        .iter()
        .find(|result| result.2.contains("\"status\":\"running\""))
        .expect("delivered member");
    let (member_agent, member) = delivered_member(delivered);
    let first_member_results = member_tool_results(&server, &member).await;
    assert!(
        first_member_results
            .last()
            .is_some_and(|result| !result.1 && result.2.contains("A_MARKER")),
        "first member exec must run on worker-a: {first_member_results:?}"
    );
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": lead, "branchId": "main"}),
        )
        .await;
    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();

    let model = TeamScriptedModel::new(
        vec![
            vec![(
                "agent",
                json!({
                    "action": "request",
                    "agentId": member_agent,
                    "sessionId": member,
                    "prompt": "check worker-b"
                }),
            )],
            vec![],
        ],
        vec![vec![("exec", json!({"command": "cat marker.txt"}))]],
    );
    model.bind_leader(&lead);
    let server = launch_stored_server(&home, model.clone(), database, None).await;
    let (view_a, task_a) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let (view_b, task_b) =
        mount_remote_with_home(&server, "worker-b", vec![home.worker_b()], home.worker_b()).await;
    let mut client = Client::connect(&server).await;
    let attached = client
        .rpc("session.attach", json!({"sessionId": lead}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let attached_b = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": lead, "target": "worker-b", "makeDefault": true}),
        )
        .await;
    assert_environments(&attached_b, &["local", "worker-a", "worker-b"], "worker-b");

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": lead, "branchId": "main", "text": "reuse member on worker-b"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !model.member_approval_waiting() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("reused member approval reached parent after restart");
    model.release_member_approval();
    let second_approval = client
        .next_notice(|notice| {
            notice["method"] == "approval.request"
                && notice["params"]["call"]["name"] == "member_approval_allow"
        })
        .await;
    assert_eq!(
        second_approval["params"]["env"], "worker-b",
        "leader approval after restart and parent switch must carry worker-b: {second_approval}"
    );
    let answer = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": lead,
                "branchId": "main",
                "requestId": second_approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(answer.get("error").is_none(), "{answer}");
    wait_for_delegation_reports(&live_session(&server, &lead), 2).await;
    let second_member_results = member_tool_results(&server, &member).await;
    assert!(
        second_member_results
            .last()
            .is_some_and(|result| !result.1 && result.2.contains("B_MARKER")),
        "reused member exec after restart must run on worker-b: {second_member_results:?}"
    );
    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_b.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_b).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remote_read_started_before_a_disable_never_reaches_the_file_service() {
    use rutis::host::CtxHost;
    use rutis_bridge::session::{
        Error as BridgeError, HostDispatch, Reply as BridgeReply, Value as BridgeValue, host_key,
    };
    use tokio::sync::Notify;

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    struct DummyService {
        reads: Arc<AtomicUsize>,
    }
    impl HostDispatch for DummyService {
        fn methods(&self) -> Option<Value> {
            Some(json!({}))
        }
        fn invoke(&self, method: &str, _args: BridgeValue) -> BridgeReply {
            if method == "read" {
                self.reads.fetch_add(1, SeqCst);
                return Ok(BridgeValue::from(json!({
                    "data": null,
                    "size": 0,
                    "eof": true
                })));
            }
            Err(BridgeError::value("unused"))
        }
    }

    struct RecoverableDescribe {
        target: &'static str,
        home: String,
        slow_once: Arc<AtomicBool>,
        slow_entered: Arc<Notify>,
        slow_release: Arc<Notify>,
    }
    impl HostDispatch for RecoverableDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            let target = self.target;
            let home = self.home.clone();
            let slow = self.slow_once.swap(false, SeqCst);
            let slow_entered = self.slow_entered.clone();
            let slow_release = self.slow_release.clone();
            Ok(BridgeValue::cancellable_future(async move {
                if slow {
                    slow_entered.notify_waiters();
                    slow_release.notified().await;
                }
                Ok(BridgeValue::from(json!({
                    "target": target,
                    "os": "linux",
                    "arch": "x86_64",
                    "home": home,
                    "roots": [home],
                    "services": ["fileStorage", "hostPlatform"]
                })))
            }))
        }
    }

    struct RecoverableEnvPlugin {
        target: &'static str,
        home: String,
        reads: Arc<AtomicUsize>,
        slow_once: Arc<AtomicBool>,
        slow_entered: Arc<Notify>,
        slow_release: Arc<Notify>,
    }
    impl rutis::host::DynPlugin for RecoverableEnvPlugin {
        fn name(&self) -> &str {
            "recoverable-env"
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let home = self.home.clone();
            let reads = self.reads.clone();
            let slow_once = self.slow_once.clone();
            let slow_entered = self.slow_entered.clone();
            let slow_release = self.slow_release.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fileStorage@{target}")),
                    Arc::new(DummyService {
                        reads: reads.clone(),
                    }),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(DummyService { reads }),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(RecoverableDescribe {
                        target,
                        home,
                        slow_once,
                        slow_entered,
                        slow_release,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    let home = Home::new();
    let remote_root = home.0.clone();
    std::fs::write(remote_root.join("AGENTS.md"), "REMOTE_RULE").unwrap();
    let (model, _) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let remote_reads = Arc::new(AtomicUsize::new(0));
    let slow_once = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let plugin = server.root().plugin(RecoverableEnvPlugin {
        target: "reviewremote",
        home: remote_root.display().to_string(),
        reads: remote_reads.clone(),
        slow_once: slow_once.clone(),
        slow_entered: entered.clone(),
        slow_release: release.clone(),
    });
    wait_fiber_active(&plugin).await;
    let target = MountTarget::remote("reviewremote").unwrap();
    server
        .service::<ExecutionEnvironments>()
        .unwrap()
        .wait_target(
            &target,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .unwrap();
    let mut client = Client::connect(&server).await;
    let mut other = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":home.local_dir(),
                "envs":["local",{"target":"reviewremote","cwd":remote_root}],
                "defaultEnv":"reviewremote","userInstructions":"off"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let path = remote_root.join("AGENTS.md");
    let p = path.as_path();
    let reads = || {
        (
            dim_agent_capabilities::prompt::testing::instruction_reads(p),
            remote_reads.load(SeqCst),
        )
    };
    let before = reads();
    assert!(before.0 > 0 && before.1 > 0, "initial reads={before:?}");
    let wait = entered.notified();
    tokio::pin!(wait);
    wait.as_mut().enable();
    slow_once.store(true, SeqCst);
    let refresh = client.rpc(
        "session.prompt.refresh",
        json!({"sessionId":id,"branchId":"main"}),
    );
    let disable = async {
        tokio::time::timeout(WAIT_TIMEOUT, wait).await.unwrap();
        let changed = other
            .rpc(
                "session.host_config.update",
                json!({
                    "sessionId":id,"expectedVersion":0,"projectInstructions":"off"
                }),
            )
            .await;
        assert!(changed.get("error").is_none(), "{changed}");
        release.notify_one();
    };
    let (result, _) = tokio::join!(refresh, disable);
    assert!(result.get("error").is_none(), "refresh={result}");
    let after = reads();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(before, after, "refresh={result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_remote_disconnect_before_only_project_off() {
    use dim_agent_capabilities::{
        prompt::sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
        prompt::state::PromptSnapshot,
    };
    let home = Home::new();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_PROJECT_R3").unwrap();
    std::fs::write(home.worker_b().join("AGENTS.md"), "REMOTE_USER_R3").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![vec![], vec![]]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote_with_home(
        &server,
        "worker-a",
        vec![home.worker_a(), home.worker_b()],
        home.worker_b(),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"envs":[{"target":"worker-a","cwd":home.worker_a()}],"defaultEnv":"worker-a"}),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    let active = |source: &str| {
        session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .any(|e| e.source == source)
    };
    run_turn(&mut client, id, "first").await;
    assert!(active(USER_INSTRUCTIONS) && active(PROJECT_INSTRUCTIONS));
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let target = MountTarget::remote("worker-a").unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !envs.available_services(&target).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    run_turn(&mut client, id, "offline control").await;
    assert!(active(USER_INSTRUCTIONS) && active(PROJECT_INSTRUCTIONS));
    let update = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
        )
        .await;
    assert!(update.get("error").is_none(), "{update}");
    run_turn(&mut client, id, "after project off").await;
    let after = (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS));
    let delta = {
        let requests = requests.lock().unwrap();
        serde_json::to_string(&requests[2].messages[requests[1].messages.len()..]).unwrap()
    };
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(after, (false, true), "model delta = {delta}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_remote_disconnect_reopens_project_without_duplicating_shared_user() {
    use dim_agent_capabilities::prompt::sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS};
    use dim_agent_capabilities::prompt::state::PromptSnapshot;

    let home = Home::new();
    std::fs::write(home.worker_b().join("AGENTS.md"), "REMOTE_SHARED_REOPEN").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_b()], home.worker_b()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"envs":[{"target":"worker-a","cwd":home.worker_b()}],"defaultEnv":"worker-a"}),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    let active = |source: &str| {
        session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .any(|entry| entry.source == source)
    };
    run_turn(&mut client, id, "warm").await;
    let version = client
        .rpc("session.host_config.get", json!({"sessionId":id}))
        .await["result"]["version"]
        .clone();
    let off = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"off"}),
        )
        .await;
    assert!(off.get("error").is_none(), "{off}");
    let refreshed = client
        .rpc(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert!(refreshed.get("error").is_none(), "{refreshed}");
    run_turn(&mut client, id, "project off").await;
    assert!(!active(PROJECT_INSTRUCTIONS) && active(USER_INSTRUCTIONS));

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let target = MountTarget::remote("worker-a").unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !envs.available_services(&target).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let version = client
        .rpc("session.host_config.get", json!({"sessionId":id}))
        .await["result"]["version"]
        .clone();
    let reopen = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    assert!(reopen.get("error").is_none(), "{reopen}");
    run_turn(&mut client, id, "offline reopen").await;
    assert!(!active(PROJECT_INSTRUCTIONS) && active(USER_INSTRUCTIONS));
    let offline = {
        let requests = requests.lock().unwrap();
        serde_json::to_string(&requests.last().unwrap().messages).unwrap()
    };
    let revoke = format!(
        "<dim-rule source=\\\"{PROJECT_INSTRUCTIONS}\\\" scope=\\\"branch\\\" op=\\\"revoke\\\">"
    );
    assert!(offline.contains(&revoke), "{offline}");

    let (_view, _task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_b()], home.worker_b()).await;
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while envs.available_services(&target).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let refreshed = client
        .rpc(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert!(refreshed.get("error").is_none(), "{refreshed}");
    run_turn(&mut client, id, "after reconnect").await;
    let body = {
        let requests = requests.lock().unwrap();
        let previous = requests.len() - 2;
        let previous_len = requests[previous].messages.len();
        serde_json::to_string(&requests.last().unwrap().messages[previous_len..]).unwrap()
    };
    let after = (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS));
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(after, (true, false), "{body}");
    assert_eq!(body.matches("REMOTE_SHARED_REOPEN").count(), 1, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_remote_connected_shared_reopen_keeps_one_copy() {
    use dim_agent_capabilities::prompt::sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS};
    use dim_agent_capabilities::prompt::state::PromptSnapshot;
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = Home::new();
    std::fs::write(home.worker_b().join("AGENTS.md"), "REMOTE_CONNECTED_REOPEN").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (_view, _task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_b()], home.worker_b()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"envs":[{"target":"worker-a","cwd":home.worker_b()}],"defaultEnv":"worker-a"}),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    let active = |source: &str| {
        session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .any(|entry| entry.source == source)
    };
    run_turn(&mut client, id, "warm").await;
    assert!(active(PROJECT_INSTRUCTIONS) && !active(USER_INSTRUCTIONS));
    let version = client
        .rpc("session.host_config.get", json!({"sessionId":id}))
        .await["result"]["version"]
        .clone();
    let off = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"off"}),
        )
        .await;
    assert!(off.get("error").is_none(), "{off}");
    let refreshed = client
        .rpc(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert!(refreshed.get("error").is_none(), "{refreshed}");
    assert!(!active(PROJECT_INSTRUCTIONS) && active(USER_INSTRUCTIONS));
    let mut checked = hold_read_after_check(id, "r6-refresh");
    let mut stale_client = Client::connect(&server).await;
    let stale_id = id.to_owned();
    let stale_refresh = tokio::spawn(async move {
        stale_client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":stale_id,"branchId":"main"}),
            )
            .await
    });
    tokio::time::timeout(WAIT_TIMEOUT, checked.arrived())
        .await
        .expect("old shared user refresh passed its checks");
    let version = client
        .rpc("session.host_config.get", json!({"sessionId":id}))
        .await["result"]["version"]
        .clone();
    let reopen = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    assert!(reopen.get("error").is_none(), "{reopen}");
    checked.release();
    let stale = stale_refresh.await.unwrap();
    assert!(stale.get("error").is_none(), "{stale}");
    run_turn(&mut client, id, "after connected reopen").await;
    let body = {
        let requests = requests.lock().unwrap();
        let previous = requests.len() - 2;
        let previous_len = requests[previous].messages.len();
        serde_json::to_string(&requests.last().unwrap().messages[previous_len..]).unwrap()
    };
    let after = (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS));
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(after, (true, false), "{body}");
    let latest = |source: &str, op: &str| {
        body.rfind(&format!(
            "<dim-rule source=\\\"{source}\\\" scope=\\\"branch\\\" op=\\\"{op}\\\">"
        ))
    };
    assert!(
        latest(PROJECT_INSTRUCTIONS, "set") > latest(PROJECT_INSTRUCTIONS, "revoke"),
        "{body}"
    );
    assert!(
        latest(USER_INSTRUCTIONS, "set") < latest(USER_INSTRUCTIONS, "revoke"),
        "{body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_remote_outside_home_off_on_switch_child() {
    use dim_agent_capabilities::prompt::testing::instruction_reads;
    use dim_agent_runtime::SessionLines;
    let home = Home::new();
    let project = home.worker_a().join("AGENTS.md");
    std::fs::write(&project, "REMOTE_BEFORE").unwrap();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_NEVER").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client.rpc("session.create",json!({"cwd":home.local_dir(),"envs":["local",{"target":"worker-a","cwd":home.worker_a()}],"defaultEnv":"worker-a","tools":["branch"]})).await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    run_turn(&mut client, id, "prime").await;
    let at = session.line("main").unwrap().sequence();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap_or_else(|| panic!("{branch}"));
    session.idle(child).await.unwrap();
    let n = instruction_reads(&project);
    std::fs::write(&project, "REMOTE_AFTER").unwrap();
    let change = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
        )
        .await;
    assert!(change.get("error").is_none(), "{change}");
    for target in ["local", "worker-a"] {
        let result = client
            .rpc(
                "session.env.set_default",
                json!({"sessionId":id,"target":target}),
            )
            .await;
        assert_eq!(result["result"]["defaultEnv"], target, "{result}");
        run_turn(&mut client, id, target).await;
    }
    assert_eq!(instruction_reads(&project), n);
    assert!(
        !serde_json::to_string(&*requests.lock().unwrap())
            .unwrap()
            .contains("LOCAL_NEVER")
    );
    assert!(
        !serde_json::to_string(&*requests.lock().unwrap())
            .unwrap()
            .contains("REMOTE_AFTER")
    );
    let version = change["result"]["version"].clone();
    let change = client
        .rpc(
            "session.host_config.update",
            json!({
                "sessionId":id,
                "expectedVersion":version,
                "projectInstructions":"auto"
            }),
        )
        .await;
    assert!(change.get("error").is_none(), "{change}");
    run_turn(&mut client, id, "reopened remote").await;
    run_turn(&mut client, id, "reopened remote settled").await;
    assert_eq!(instruction_reads(&project), n + 1);
    let reopened =
        serde_json::to_string(&requests.lock().unwrap().last().unwrap().messages).unwrap();
    assert!(reopened.contains("REMOTE_AFTER"), "{reopened}");
    assert!(!reopened.contains("LOCAL_NEVER"), "{reopened}");
    server.shutdown();
    server.join().await.unwrap();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_remote_shared_connected() {
    r5_remote_shared(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_remote_shared_disconnected() {
    r5_remote_shared(true).await;
}

async fn r5_remote_shared(disconnect: bool) {
    use dim_agent_capabilities::{
        prompt::sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
        prompt::state::PromptSnapshot,
        prompt::testing::instruction_reads,
    };
    let home = Home::new();
    let file = home.worker_a().join("AGENTS.md");
    std::fs::write(&file, "R5_SHARED_REMOTE").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "envs":[{"target":"worker-a","cwd":home.worker_a()}],"defaultEnv":"worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    let active = |source: &str| {
        session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .any(|e| e.source == source && e.body.contains("R5_SHARED_REMOTE"))
    };
    run_turn(&mut client, id, "first").await;
    assert!(active(PROJECT_INSTRUCTIONS) && !active(USER_INSTRUCTIONS));
    let n = instruction_reads(&file);
    let mut remote = Some((view, task));
    if disconnect {
        let (view, task) = remote.take().unwrap();
        let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
        let envs = server.service::<ExecutionEnvironments>().unwrap();
        let target = MountTarget::remote("worker-a").unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, async {
            while !envs.available_services(&target).is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    run_turn(&mut client, id, "control").await;
    assert!(active(PROJECT_INSTRUCTIONS) && !active(USER_INSTRUCTIONS));
    let update = client
        .rpc(
            "session.host_config.update",
            json!({
                "sessionId":id,"expectedVersion":0,"projectInstructions":"off"
            }),
        )
        .await;
    assert!(update.get("error").is_none(), "{update}");
    run_turn(&mut client, id, "after").await;
    let after = (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS));
    let delta = {
        let requests = requests.lock().unwrap();
        serde_json::to_string(&requests[2].messages[requests[1].messages.len()..]).unwrap()
    };
    let extra = instruction_reads(&file) - n;
    assert_eq!(after, (false, false));
    assert_eq!(extra, 0);
    assert!(delta.contains(PROJECT_INSTRUCTIONS) && delta.contains("revoke"));
    if !disconnect {
        let refresh = client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await;
        assert!(refresh.get("error").is_none(), "{refresh}");
        assert_eq!(
            (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS)),
            (false, true)
        );
        assert_eq!(instruction_reads(&file) - n, 1);
        run_turn(&mut client, id, "after refresh").await;
        let after_refresh = {
            let requests = requests.lock().unwrap();
            serde_json::to_string(&requests[3].messages).unwrap()
        };
        assert!(
            after_refresh.contains(USER_INSTRUCTIONS) && after_refresh.contains("R5_SHARED_REMOTE")
        );
        assert_eq!(instruction_reads(&file) - n, 1);
    }
    server.shutdown();
    server.join().await.unwrap();
    if let Some((view, task)) = remote {
        let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_remote_switch_control() {
    r5_switch_user(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_remote_switch_project_disabled() {
    r5_switch_user(true).await;
}

async fn r5_switch_user(disable: bool) {
    use dim_agent_capabilities::{
        prompt::sources::USER_INSTRUCTIONS,
        prompt::state::PromptSnapshot,
        prompt::testing::{hold_first_preparation, instruction_reads},
    };
    let home = Home::new();
    let first = home.worker_a();
    let second = home.worker_b();
    for (dir, token) in [(&first, "A"), (&second, "B")] {
        std::fs::create_dir(dir.join("work")).unwrap();
        std::fs::write(dir.join("work/AGENTS.md"), format!("R5_PROJECT_{token}")).unwrap();
        std::fs::write(dir.join("AGENTS.md"), format!("R5_USER_{token}")).unwrap();
    }
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (a, ta) =
        mount_remote_with_home(&server, "worker-a", vec![first.clone()], first.clone()).await;
    let (b, tb) =
        mount_remote_with_home(&server, "worker-b", vec![second.clone()], second.clone()).await;
    let mut client = Client::connect(&server).await;
    let mut other = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "envs":[
                    {"target":"worker-a","cwd":first.join("work")},
                    {"target":"worker-b","cwd":second.join("work")}
                ],
                "defaultEnv":"worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    run_turn(&mut client, id, "first").await;
    if disable {
        let update = client
            .rpc(
                "session.host_config.update",
                json!({
                    "sessionId":id,"expectedVersion":0,"projectInstructions":"off"
                }),
            )
            .await;
        assert!(update.get("error").is_none(), "{update}");
    }
    let mut held = hold_first_preparation(id, "main");
    let reads = || {
        (
            instruction_reads(&second.join("work/AGENTS.md")),
            instruction_reads(&second.join("AGENTS.md")),
        )
    };
    let before = reads();
    let during = async {
        tokio::time::timeout(WAIT_TIMEOUT, held.arrived())
            .await
            .unwrap();
        let response = other
            .rpc(
                "session.env.set_default",
                json!({"sessionId":id,"target":"worker-b"}),
            )
            .await;
        held.release();
        assert_eq!(response["result"]["defaultEnv"], "worker-b", "{response}");
        response["result"]["outcome"].clone()
    };
    let (_, _outcome) = tokio::join!(run_turn(&mut client, id, "during"), during);
    run_turn(&mut client, id, "after").await;
    let current = session
        .line("main")
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap()
        .entries
        .into_values()
        .find(|entry| entry.source == USER_INSTRUCTIONS)
        .map(|entry| entry.body);
    let next = serde_json::to_string(&requests.lock().unwrap()[2].messages).unwrap();
    let extra = (reads().0 - before.0, reads().1 - before.1);
    server.shutdown();
    server.join().await.unwrap();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, b.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, ta).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, tb).await;
    assert_eq!(extra.1, 1);
    if disable {
        assert_eq!(extra.0, 0);
        assert!(!next.contains("R5_PROJECT_B"));
    }
    assert!(current.is_some_and(|v| v.contains("R5_USER_B")));
    assert!(next.contains("R5_USER_B"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r5_offline_without_switches() {
    use dim_agent_capabilities::{
        prompt::sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
        prompt::state::PromptSnapshot,
        prompt::testing::instruction_reads,
    };
    let home = Home::new();
    let p = home.worker_a().join("AGENTS.md");
    let u = home.worker_b().join("AGENTS.md");
    std::fs::write(&p, "R5_REMOTE_P").unwrap();
    std::fs::write(&u, "R5_REMOTE_U").unwrap();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote_with_home(
        &server,
        "worker-a",
        vec![home.worker_a(), home.worker_b()],
        home.worker_b(),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "envs":[{"target":"worker-a","cwd":home.worker_a()}],"defaultEnv":"worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    let state = || {
        let snapshot = session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap();
        let active = |name: &str| snapshot.entries.values().any(|e| e.source == name);
        (
            active(PROJECT_INSTRUCTIONS),
            active(USER_INSTRUCTIONS),
            instruction_reads(&p),
            instruction_reads(&u),
        )
    };
    run_turn(&mut client, id, "first").await;
    let online = state();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let target = MountTarget::remote("worker-a").unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !envs.available_services(&target).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    run_turn(&mut client, id, "offline").await;
    let offline = state();
    let refresh = client
        .rpc(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert!(refresh.get("error").is_none(), "{refresh}");
    run_turn(&mut client, id, "after refresh").await;
    let after = state();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(online, offline);
    assert_eq!(after, (false, false, online.2, online.3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r7_switch_to_shared_home_drops_previous_user() {
    use dim_agent_capabilities::{
        prompt::sources::{ENVIRONMENT, PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
        prompt::state::PromptSnapshot,
        prompt::testing::{hold_read_after_check, instruction_reads},
    };
    for shared in [false, true] {
        let home = Home::new();
        let first = home.worker_a();
        let second = home.worker_b();
        for (dir, token) in [(&first, "A"), (&second, "B")] {
            std::fs::create_dir(dir.join("work")).unwrap();
            std::fs::write(dir.join("work/AGENTS.md"), format!("R7_PROJECT_{token}")).unwrap();
            std::fs::write(dir.join("AGENTS.md"), format!("R7_USER_{token}")).unwrap();
        }
        let (model, requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model, false).await;
        let (a, ta) =
            mount_remote_with_home(&server, "worker-a", vec![first.clone()], first.clone()).await;
        let (b, tb) =
            mount_remote_with_home(&server, "worker-b", vec![second.clone()], second.clone()).await;
        let mut client = Client::connect(&server).await;
        let mut other = Client::connect(&server).await;
        let cwd = if shared {
            second.clone()
        } else {
            second.join("work")
        };
        let created = client
            .rpc(
                "session.create",
                json!({
                    "envs":[
                        {"target":"worker-a","cwd":first.join("work")},
                        {"target":"worker-b","cwd":cwd}
                    ],
                    "defaultEnv":"worker-a"
                }),
            )
            .await;
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = live_session(&server, id);
        let active = |source: &str| {
            session
                .line("main")
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .entries
                .into_values()
                .find(|e| e.source == source)
                .map(|e| e.body)
        };
        run_turn(&mut client, id, "prime A").await;
        assert!(active(USER_INSTRUCTIONS).unwrap().contains("R7_USER_A"));
        let reads = || instruction_reads(&second.join("AGENTS.md"));
        let before = reads();
        let mut held = hold_read_after_check(id, "r6-refresh");
        let disable = async {
            tokio::time::timeout(WAIT_TIMEOUT, held.arrived())
                .await
                .unwrap();
            let observed = reads() - before;
            let update = other
                .rpc(
                    "session.host_config.update",
                    json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
                )
                .await;
            held.release();
            assert!(update.get("error").is_none(), "{update}");
            assert_eq!(observed, 1);
        };
        let (switch, ()) = tokio::join!(
            client.rpc(
                "session.env.set_default",
                json!({"sessionId":id,"target":"worker-b"})
            ),
            disable
        );
        drop(held);
        assert_eq!(switch["result"]["defaultEnv"], "worker-b", "{switch}");
        assert_eq!(switch["result"]["outcome"], "adopted", "{switch}");
        let env = active(ENVIRONMENT).unwrap();
        let after_switch = active(USER_INSTRUCTIONS);
        run_turn(&mut client, id, "first in B").await;
        let after_turn = active(USER_INSTRUCTIONS);
        let project = active(PROJECT_INSTRUCTIONS);
        let body = serde_json::to_string(&requests.lock().unwrap()[1].messages).unwrap();
        let refresh = client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await;
        let recovered = active(USER_INSTRUCTIONS);
        server.shutdown();
        server.join().await.unwrap();
        let _ = tokio::time::timeout(WAIT_TIMEOUT, a.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, b.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, ta).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, tb).await;
        assert!(
            env.contains("id=\"worker-b\" status=\"online\" default=\"true\""),
            "{env}"
        );
        assert!(refresh.get("error").is_none(), "{refresh}");
        assert!(recovered.unwrap().contains("R7_USER_B"));
        assert_eq!(project, None);
        assert!(!body.contains("R7_PROJECT_B"), "{body}");
        let revoked = body.contains(&format!(
            "source=\\\"{USER_INSTRUCTIONS}\\\" scope=\\\"branch\\\" op=\\\"revoke\\\""
        ));
        let valid = |entry: &Option<String>| match entry {
            None => shared,
            Some(text) => text.contains("R7_USER_B"),
        };
        assert!(
            valid(&after_switch) && valid(&after_turn) && (revoked || body.contains("R7_USER_B")),
            "shared={shared}, switch={switch}, before={after_switch:?}, after={after_turn:?}, request={body}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hanging_remote_agents_read_does_not_block_reply_or_later_switch() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_BEFORE_HANG").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "HANGING_REMOTE_RULE").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    let (backing, gate) = mount_gated_remote(&server, "worker-a", home.worker_a(), 0).await;
    let mut client = Client::connect(&server).await;
    let mut observer = Client::connect(&server).await;

    let created = client
        .rpc("session.create", json!({"cwd": home.local_dir()}))
        .await;
    let sid = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    assert!(
        observer
            .rpc("session.attach", json!({"sessionId": sid}))
            .await
            .get("error")
            .is_none()
    );
    model.push_turn(vec![vec![]]);
    run_turn(&mut client, &sid, "baseline local turn").await;
    let baseline = serde_json::to_string(&requests.lock().unwrap()[0].messages).unwrap();
    assert!(baseline.contains("LOCAL_BEFORE_HANG"), "{baseline}");

    let mut hanging_attach = Box::pin(client.rpc(
        "session.env.attach",
        json!({"sessionId": sid, "target": "worker-a", "makeDefault": true}),
    ));
    tokio::select! {
        reply = &mut hanging_attach => panic!("attach returned before remote read arrived: {reply}"),
        arrived = tokio::time::timeout(WAIT_TIMEOUT, gate.arrived()) => {
            arrived.expect("remote AGENTS.md read arrived and blocked");
        }
    }

    let switch_back = tokio::time::timeout(
        Duration::from_secs(2),
        observer.rpc(
            "session.env.set_default",
            json!({"sessionId": sid, "target": "local"}),
        ),
    )
    .await
    .expect("later environment switch must not be blocked by hanging remote read");
    assert!(switch_back.get("error").is_none(), "{switch_back}");
    assert_environments(&switch_back, &["local", "worker-a"], "local");

    let first_reply = tokio::time::timeout(Duration::from_secs(2), hanging_attach)
        .await
        .expect("superseded hanging switch must settle immediately after later switch");
    assert!(first_reply.get("error").is_none(), "{first_reply}");
    assert_environments(&first_reply, &["local", "worker-a"], "local");
    assert_eq!(
        first_reply["result"]["version"], switch_back["result"]["version"],
        "late reply must reflect current version: {first_reply} vs {switch_back}"
    );

    let mut bounded_switch = Box::pin(client.rpc(
        "session.env.set_default",
        json!({"sessionId": sid, "target": "worker-a"}),
    ));
    tokio::select! {
        reply = &mut bounded_switch => panic!("switch returned before remote read arrived: {reply}"),
        arrived = tokio::time::timeout(WAIT_TIMEOUT, gate.arrived()) => {
            arrived.expect("second remote AGENTS.md read arrived and blocked");
        }
    }
    let bounded_reply = tokio::time::timeout(WAIT_TIMEOUT, bounded_switch)
        .await
        .expect("switch with hanging remote AGENTS.md read must reply in bounded time");
    assert!(bounded_reply.get("error").is_none(), "{bounded_reply}");
    assert_environments(&bounded_reply, &["local", "worker-a"], "worker-a");
    let notice = tokio::time::timeout(
        WAIT_TIMEOUT,
        observer.next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["sessionId"] == sid
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["version"] == bounded_reply["result"]["version"]
                && msg["params"]["data"]["defaultEnv"] == "worker-a"
        }),
    )
    .await
    .expect("other client must receive notice for bounded switch");
    assert_eq!(notice["params"]["data"]["defaultEnv"], "worker-a");

    let prev_len = requests.lock().unwrap()[0].messages.len();
    model.push_turn(vec![vec![]]);
    run_turn(&mut client, &sid, "turn after bounded remote read timeout").await;
    let next_messages = requests.lock().unwrap()[1].messages.clone();
    let full = serde_json::to_string(&next_messages).unwrap();
    let delta = serde_json::to_string(&next_messages[prev_len..]).unwrap();
    assert!(
        last_environments_block(&full).contains(r#"<execution_environments default=\"worker-a\">"#),
        "{full}"
    );
    assert!(
        delta.contains(r#"source=\"dim/instructions/project\" scope=\"branch\" op=\"revoke\""#),
        "previous local AGENTS.md must be revoked when remote read times out: {delta}"
    );
    assert!(!delta.contains("LOCAL_BEFORE_HANG"), "{delta}");
    assert!(!delta.contains("HANGING_REMOTE_RULE"), "{delta}");

    gate.release();
    backing.dispose().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switch_to_local_with_unreadable_agents_md_updates_environment_and_revokes_previous_rules()
{
    #[cfg(unix)]
    struct RestoreMode(PathBuf);
    #[cfg(unix)]
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
        }
    }

    let home = Home::new();
    let remote_project = home.worker_a().join("AGENTS.md");
    let remote_user = home.worker_b().join("AGENTS.md");
    let local_project = home.local_dir().join("AGENTS.md");
    let local_user = home.0.join("user/AGENTS.md");
    std::fs::create_dir_all(local_user.parent().unwrap()).unwrap();
    std::fs::write(&remote_project, "REMOTE_PROJECT_RULE_3154").unwrap();
    std::fs::write(&remote_user, "REMOTE_USER_RULE_3154").unwrap();
    std::fs::write(&local_project, [0xff_u8]).unwrap();
    std::fs::write(&local_user, [0xff_u8]).unwrap();

    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    let (view, task) = mount_remote_with_home(
        &server,
        "worker-a",
        vec![home.worker_a(), home.worker_b()],
        home.worker_b(),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let mut observer = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", {"target": "worker-a", "cwd": home.worker_a()}],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let sid = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    assert!(
        observer
            .rpc("session.attach", json!({"sessionId": sid}))
            .await
            .get("error")
            .is_none()
    );

    model.push_turn(vec![vec![]]);
    run_turn(&mut client, &sid, "remote baseline").await;
    let baseline_msgs = requests.lock().unwrap()[0].messages.clone();
    let baseline = serde_json::to_string(&baseline_msgs).unwrap();
    assert!(
        baseline.contains("REMOTE_PROJECT_RULE_3154") && baseline.contains("REMOTE_USER_RULE_3154"),
        "{baseline}"
    );

    let switched = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": sid, "target": "local"}),
        )
        .await;
    assert!(
        switched.get("error").is_none(),
        "switch to local with invalid UTF-8 AGENTS.md must succeed: {switched}"
    );
    assert_environments(&switched, &["local", "worker-a"], "local");
    tokio::time::timeout(
        WAIT_TIMEOUT,
        observer.next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["sessionId"] == sid
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["data"]["defaultEnv"] == "local"
        }),
    )
    .await
    .expect("observer must receive notice on switch to local with unreadable AGENTS.md");

    model.push_turn(vec![vec![]]);
    run_turn(&mut client, &sid, "after invalid utf8 local switch").await;
    let after_utf8_msgs = requests.lock().unwrap()[1].messages.clone();
    let after_utf8_full = serde_json::to_string(&after_utf8_msgs).unwrap();
    let after_utf8_delta = serde_json::to_string(&after_utf8_msgs[baseline_msgs.len()..]).unwrap();
    assert!(
        last_environments_block(&after_utf8_full)
            .contains(r#"<execution_environments default=\"local\">"#),
        "{after_utf8_full}"
    );
    assert!(
        after_utf8_delta
            .contains(r#"source=\"dim/instructions/project\" scope=\"branch\" op=\"revoke\""#),
        "project AGENTS.md must be revoked: {after_utf8_delta}"
    );
    assert!(
        after_utf8_delta
            .contains(r#"source=\"dim/instructions/user\" scope=\"branch\" op=\"revoke\""#),
        "user AGENTS.md must be revoked: {after_utf8_delta}"
    );
    assert!(
        !after_utf8_delta.contains("REMOTE_PROJECT_RULE_3154")
            && !after_utf8_delta.contains("REMOTE_USER_RULE_3154"),
        "{after_utf8_delta}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let back_remote = client
            .rpc(
                "session.env.set_default",
                json!({"sessionId": sid, "target": "worker-a"}),
            )
            .await;
        assert!(back_remote.get("error").is_none(), "{back_remote}");
        model.push_turn(vec![vec![]]);
        run_turn(&mut client, &sid, "back on remote").await;
        let remote_again_len = requests.lock().unwrap()[2].messages.len();

        std::fs::write(&local_project, "UNREADABLE_LOCAL_PROJECT").unwrap();
        std::fs::write(&local_user, "UNREADABLE_LOCAL_USER").unwrap();
        std::fs::set_permissions(&local_project, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::set_permissions(&local_user, std::fs::Permissions::from_mode(0o000)).unwrap();
        let _restore_project = RestoreMode(local_project.clone());
        let _restore_user = RestoreMode(local_user.clone());

        let switched_perm = client
            .rpc(
                "session.env.set_default",
                json!({"sessionId": sid, "target": "local"}),
            )
            .await;
        assert!(
            switched_perm.get("error").is_none(),
            "switch to local with chmod 000 AGENTS.md must succeed: {switched_perm}"
        );
        assert_environments(&switched_perm, &["local", "worker-a"], "local");
        model.push_turn(vec![vec![]]);
        run_turn(&mut client, &sid, "after chmod 000 local switch").await;
        let after_perm_msgs = requests.lock().unwrap()[3].messages.clone();
        let after_perm_full = serde_json::to_string(&after_perm_msgs).unwrap();
        let after_perm_delta = serde_json::to_string(&after_perm_msgs[remote_again_len..]).unwrap();
        assert!(
            last_environments_block(&after_perm_full)
                .contains(r#"<execution_environments default=\"local\">"#),
            "{after_perm_full}"
        );
        assert!(
            after_perm_delta
                .contains(r#"source=\"dim/instructions/project\" scope=\"branch\" op=\"revoke\""#),
            "project AGENTS.md must be revoked on permission denied: {after_perm_delta}"
        );
        assert!(
            after_perm_delta
                .contains(r#"source=\"dim/instructions/user\" scope=\"branch\" op=\"revoke\""#),
            "user AGENTS.md must be revoked on permission denied: {after_perm_delta}"
        );
        assert!(
            !after_perm_delta.contains("REMOTE_PROJECT_RULE_3154")
                && !after_perm_delta.contains("REMOTE_USER_RULE_3154")
                && !after_perm_delta.contains("UNREADABLE_LOCAL_PROJECT")
                && !after_perm_delta.contains("UNREADABLE_LOCAL_USER"),
            "{after_perm_delta}"
        );
    }

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saved_switch_overlapping_refresh_succeeds_and_unsaved_switch_keeps_error() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_INITIAL_3154").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_TARGET_3154").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    let (backing, gate) = mount_gated_remote(&server, "worker-a", home.worker_a(), 0).await;
    let mut client = Client::connect(&server).await;
    let mut observer = Client::connect(&server).await;

    let created = client
        .rpc("session.create", json!({"cwd": home.local_dir()}))
        .await;
    let sid = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    assert!(
        observer
            .rpc("session.attach", json!({"sessionId": sid}))
            .await
            .get("error")
            .is_none()
    );

    let not_allowed = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": sid, "target": "worker-a"}),
        )
        .await;
    assert_eq!(
        not_allowed["error"]["data"]["appError"], "env_not_allowed",
        "unsaved switch to unattached target must keep env_not_allowed: {not_allowed}"
    );
    let last_remaining = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": sid, "target": "local"}),
        )
        .await;
    assert_eq!(
        last_remaining["error"]["data"]["appError"], "env_last_remaining",
        "unsaved detach of last environment must keep env_last_remaining: {last_remaining}"
    );
    assert!(
        !observer.notices.iter().any(|msg| {
            msg["method"] == "session.notice" && msg["params"]["source"] == "SessionEnvironments"
        }),
        "unsaved switches must not broadcast environment notices: {:?}",
        observer.notices
    );

    let results_before = chain_events(&live_session(&server, &sid), "main", ..)
        .await
        .unwrap()
        .into_iter()
        .filter(|event| matches!(&event.kind, EventKind::PromptConfigureResult(_)))
        .count();
    let (attach_reply, ()) = tokio::join!(
        client.rpc(
            "session.env.attach",
            json!({"sessionId": sid, "target": "worker-a", "makeDefault": true}),
        ),
        async {
            tokio::time::timeout(WAIT_TIMEOUT, gate.arrived())
                .await
                .expect("switch paused on remote AGENTS.md read");
            let mut refresh = Box::pin(observer.rpc(
                "session.prompt.refresh",
                json!({"sessionId": sid, "branchId": "main"}),
            ));
            tokio::select! {
                reply = &mut refresh => {
                    panic!("overlapping refresh finished before reaching remote read: {reply}");
                }
                arrived = tokio::time::timeout(WAIT_TIMEOUT, gate.arrived()) => {
                    arrived.expect("overlapping refresh reached remote AGENTS.md read");
                }
            }
            let wait_superseded = async {
                loop {
                    let results: Vec<_> = chain_events(&live_session(&server, &sid), "main", ..)
                        .await
                        .unwrap()
                        .into_iter()
                        .filter(|event| matches!(&event.kind, EventKind::PromptConfigureResult(_)))
                        .collect();
                    if results.len() > results_before {
                        let seq = results.last().unwrap().sequence;
                        live_session(&server, &sid)
                            .line("main")
                            .unwrap()
                            .reached(seq)
                            .await
                            .unwrap();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            tokio::select! {
                reply = &mut refresh => {
                    panic!("overlapping refresh must not be superseded while in flight: {reply}");
                }
                result = tokio::time::timeout(WAIT_TIMEOUT, wait_superseded) => {
                    result.expect("superseded switch attempt settled");
                }
            }
            gate.release();
            let refreshed = tokio::time::timeout(WAIT_TIMEOUT, refresh)
                .await
                .expect("overlapping prompt refresh completed");
            assert_eq!(refreshed["result"]["outcome"], "adopted", "{refreshed}");
        }
    );
    assert!(
        attach_reply.get("error").is_none(),
        "saved switch overlapping with prompt refresh must succeed: {attach_reply}"
    );
    assert_environments(&attach_reply, &["local", "worker-a"], "worker-a");
    let notice = tokio::time::timeout(
        WAIT_TIMEOUT,
        observer.next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["sessionId"] == sid
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["data"]["defaultEnv"] == "worker-a"
        }),
    )
    .await
    .expect("observer must receive notice when saved switch overlaps prompt refresh");
    assert_eq!(
        notice["params"]["data"]["version"],
        attach_reply["result"]["version"]
    );

    model.push_turn(vec![vec![]]);
    run_turn(
        &mut client,
        &sid,
        "verify model rules after overlapped switch",
    )
    .await;
    let body = serde_json::to_string(&requests.lock().unwrap()[0].messages).unwrap();
    assert!(
        last_environments_block(&body).contains(r#"<execution_environments default=\"worker-a\">"#),
        "{body}"
    );
    let latest_project = body
        .rsplit_once(r#"<dim-rule source=\"dim/instructions/project\""#)
        .expect("project rule")
        .1
        .split_once("</dim-rule>")
        .expect("closed rule")
        .0;
    assert!(
        latest_project.contains("REMOTE_TARGET_3154")
            && !latest_project.contains("LOCAL_INITIAL_3154"),
        "latest project rule must be worker-a after overlapped switch: {latest_project}"
    );

    gate.release();
    drop(observer);
    drop(client);
    backing.dispose().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
mod background_disconnect {
    use super::*;
    use dim_agent_capabilities::environment::{RemoteHostInfo, RemoteShellStatus};
    use dim_agent_capabilities::host::{ToolExecutionContext, cancelled_on};
    use dim_agent_capabilities::host_platform::{
        ExecShellRuntime, Os, OutputEncoding, OutputPathReply, ShellEdition, ShellSource,
        SpawnReply, SpawnRequest, TaskFailure, WaitReply, WaitRequest, WaitStatus,
    };
    use dim_agent_capabilities::tool_registry::{RunCall, ToolRegistry};
    use dim_agent_capabilities::workspace_tools::background::testing::{hold_retain, hold_start};
    use dim_agent_capabilities::workspace_tools::background::{BackgroundExec, WAKE_TASK_TAG};
    use rutis::host::CtxHost;
    use rutis_bridge::session::{
        Error as BridgeError, HostDispatch, Reply as BridgeReply, Value as BridgeValue, host_key,
    };
    use std::collections::HashMap;
    use tokio::sync::{Notify, watch};

    struct UnusedFsHost;

    impl HostDispatch for UnusedFsHost {
        fn methods(&self) -> Option<Value> {
            Some(json!({}))
        }

        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Err(BridgeError::value("unused"))
        }
    }

    struct AbsentPathDescribe {
        target: &'static str,
        remote_home: String,
        remote_root: String,
    }

    impl HostDispatch for AbsentPathDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }

        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Ok(BridgeValue::from(json!({
                "target": self.target,
                "os": "linux",
                "arch": "x86_64",
                "home": self.remote_home,
                "roots": [self.remote_root],
                "services": ["fileStorage", "hostPlatform"]
            })))
        }
    }

    fn fake_wait_reply(
        status: WaitStatus,
        failure: Option<TaskFailure>,
        output_path: String,
    ) -> BridgeValue {
        BridgeValue::from(
            serde_json::to_value(WaitReply {
                status,
                text: None,
                exit_code: None,
                signal: None,
                duration_ms: 0,
                output_path: Some(output_path),
                output_bytes: 0,
                output_truncated: false,
                preview: String::new(),
                preview_truncated: false,
                failure,
                failure_note: None,
            })
            .unwrap(),
        )
    }

    struct DisconnectPlatform {
        remote_home: String,
        remote_root: String,
        tasks: Arc<Mutex<HashMap<String, (String, String)>>>,
        disconnected: watch::Sender<bool>,
        retain_started: Arc<Notify>,
        retain_release: Arc<Notify>,
        wait_started: Arc<Notify>,
        wait_release: Arc<Notify>,
        wait_calls: Arc<Mutex<HashMap<String, usize>>>,
        kills: Arc<Mutex<Vec<String>>>,
    }

    impl HostDispatch for DisconnectPlatform {
        fn methods(&self) -> Option<Value> {
            Some(json!({
                "info": "async",
                "spawn": "async",
                "wait": "async",
                "kill": "async",
                "settle": "async",
                "tail": "async",
                "retainOutput": "async"
            }))
        }

        fn invoke(&self, method: &str, args: BridgeValue) -> BridgeReply {
            let mut arg_list = match args {
                BridgeValue::List(items) => items.into_iter(),
                other => vec![other].into_iter(),
            };
            match method {
                "info" => {
                    let info = RemoteHostInfo {
                        os: Os::Linux,
                        arch: "x86_64".into(),
                        home: self.remote_home.clone(),
                        timezone: None,
                        exec_root: self.remote_root.clone(),
                        platform_roots: vec![self.remote_root.clone()],
                        exec_shell: RemoteShellStatus::Available(ExecShellRuntime {
                            executable_path: "/bin/sh".into(),
                            edition: ShellEdition::Sh,
                            source: ShellSource::Fallback,
                            output_encoding: OutputEncoding::Utf8,
                        }),
                    };
                    Ok(BridgeValue::from(serde_json::to_value(info).unwrap()))
                }
                "spawn" => {
                    let req: SpawnRequest =
                        serde_json::from_value(arg_list.next().unwrap().json().unwrap()).unwrap();
                    let output_path = format!("{}/{}.log", req.output_dir, req.task_id);
                    self.tasks
                        .lock()
                        .unwrap()
                        .insert(req.task_id.clone(), (req.command, output_path.clone()));
                    let reply = SpawnReply {
                        task_id: req.task_id,
                        output_path: Some(output_path),
                    };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "retainOutput" => {
                    let task_id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let (command, output_path) = self.tasks.lock().unwrap()[&task_id].clone();
                    if command.starts_with("handoff-io-") {
                        return Err(BridgeError::binding(
                            "output_unavailable",
                            "no space left on device".into(),
                            None,
                        ));
                    }
                    if command.starts_with("retain-success-cancel") {
                        let started = self.retain_started.clone();
                        let release = self.retain_release.clone();
                        return Ok(BridgeValue::future(async move {
                            started.notify_one();
                            release.notified().await;
                            tokio::task::yield_now().await;
                            Ok(BridgeValue::from(
                                serde_json::to_value(OutputPathReply { output_path }).unwrap(),
                            ))
                        }));
                    }
                    if command.starts_with("retain-dropped") {
                        let started = self.retain_started.clone();
                        let mut disconnected = self.disconnected.subscribe();
                        return Ok(BridgeValue::future(async move {
                            started.notify_one();
                            let _ = disconnected.wait_for(|value| *value).await;
                            Err(BridgeError::Transport(
                                "the remote environment went away".into(),
                            ))
                        }));
                    }
                    if *self.disconnected.borrow() {
                        return Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ));
                    }
                    let reply = OutputPathReply { output_path };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "tail" => Ok(BridgeValue::from(json!({
                    "text": "remote-running-tail",
                    "totalBytes": 16,
                    "truncated": false
                }))),
                "wait" => {
                    let req: WaitRequest =
                        serde_json::from_value(arg_list.next().unwrap().json().unwrap()).unwrap();
                    let (command, output_path) = self.tasks.lock().unwrap()[&req.task_id].clone();
                    if command.ends_with("-missing") && *self.disconnected.borrow() {
                        return Err(BridgeError::binding(
                            "task_unknown",
                            "unknown execution task".into(),
                            None,
                        ));
                    }
                    if command == "handoff-io-healthy" {
                        return Ok(fake_wait_reply(WaitStatus::Cancelled, None, output_path));
                    }
                    if command.starts_with("retain-success-cancel") {
                        if command.ends_with("-healthy") {
                            return Ok(fake_wait_reply(WaitStatus::Cancelled, None, output_path));
                        }
                        return Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ));
                    }
                    if command.starts_with("fg-wait-error-") {
                        return Err(BridgeError::binding(
                            "failed",
                            "wait failed on remote".into(),
                            None,
                        ));
                    }
                    if command.starts_with("fg-cancel-") {
                        let calls = {
                            let mut calls = self.wait_calls.lock().unwrap();
                            let calls = calls.entry(req.task_id.clone()).or_insert(0);
                            *calls += 1;
                            *calls
                        };
                        let started = self.wait_started.clone();
                        let release = self.wait_release.clone();
                        let command = command.clone();
                        return Ok(BridgeValue::future(async move {
                            if calls == 1 {
                                started.notify_one();
                                release.notified().await;
                                return Err(BridgeError::binding(
                                    "cancelled",
                                    "cancelled".into(),
                                    None,
                                ));
                            }
                            if command == "fg-cancel-healthy" {
                                return Ok(fake_wait_reply(
                                    WaitStatus::Cancelled,
                                    None,
                                    output_path,
                                ));
                            }
                            if command == "fg-cancel-wait-missing" {
                                return Err(BridgeError::binding(
                                    "task_unknown",
                                    "unknown execution task".into(),
                                    None,
                                ));
                            }
                            Err(BridgeError::Transport(
                                "the remote environment went away".into(),
                            ))
                        }));
                    }
                    if command.starts_with("stop-unload") {
                        let calls = {
                            let mut calls = self.wait_calls.lock().unwrap();
                            let calls = calls.entry(req.task_id.clone()).or_insert(0);
                            *calls += 1;
                            *calls
                        };
                        let started = self.wait_started.clone();
                        let release = self.wait_release.clone();
                        let command = command.clone();
                        return Ok(BridgeValue::future(async move {
                            if calls == 1 {
                                started.notify_one();
                                release.notified().await;
                                if command == "stop-unload-first" {
                                    return Ok(fake_wait_reply(
                                        WaitStatus::Cancelled,
                                        Some(TaskFailure::OwnerUnloaded),
                                        output_path,
                                    ));
                                }
                                return Err(BridgeError::binding(
                                    "cancelled",
                                    "cancelled".into(),
                                    None,
                                ));
                            }
                            if command == "stop-unload-probe-pending" {
                                started.notify_one();
                                release.notified().await;
                            }
                            let status = if command == "stop-unload-second-failed" {
                                WaitStatus::Failed
                            } else {
                                WaitStatus::Cancelled
                            };
                            Ok(fake_wait_reply(
                                status,
                                Some(TaskFailure::OwnerUnloaded),
                                output_path,
                            ))
                        }));
                    }
                    if req.timeout_ms.is_some() {
                        let reply = WaitReply {
                            status: WaitStatus::Running,
                            text: None,
                            exit_code: None,
                            signal: None,
                            duration_ms: 0,
                            output_path: Some(output_path),
                            output_bytes: 0,
                            output_truncated: false,
                            preview: format!("{command}-preview"),
                            preview_truncated: false,
                            failure: None,
                            failure_note: None,
                        };
                        return Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()));
                    }
                    let mut disconnected = self.disconnected.subscribe();
                    Ok(BridgeValue::future(async move {
                        let _ = disconnected.wait_for(|value| *value).await;
                        Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ))
                    }))
                }
                "kill" => {
                    let task_id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let command = self.tasks.lock().unwrap()[&task_id].0.clone();
                    self.kills.lock().unwrap().push(command.clone());
                    if matches!(
                        command.as_str(),
                        "stop-unload-probe-pending"
                            | "handoff-io-kill-refused"
                            | "fg-wait-error-refused"
                    ) {
                        return Err(BridgeError::binding("failed", "kill refused".into(), None));
                    }
                    if matches!(
                        command.as_str(),
                        "handoff-io-lost"
                            | "handoff-close-lost"
                            | "handoff-close-missing"
                            | "stop-unload-probe-missing"
                            | "retain-success-cancel"
                            | "retain-success-cancel-missing"
                            | "fg-cancel-disconnect"
                            | "fg-wait-error-disconnect"
                    ) {
                        self.disconnected.send_replace(true);
                        return Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ));
                    }
                    Ok(BridgeValue::from(Value::Null))
                }
                "settle" if *self.disconnected.borrow() => {
                    let id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let command = self.tasks.lock().unwrap()[&id].0.clone();
                    if command.starts_with("handoff-")
                        || command.starts_with("retain-success-cancel")
                        || command.starts_with("stop-unload-probe-")
                    {
                        return Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ));
                    }
                    Ok(BridgeValue::from(Value::Null))
                }
                "settle" => {
                    let id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let command = self
                        .tasks
                        .lock()
                        .unwrap()
                        .get(&id)
                        .map(|(command, _)| command.clone());
                    if command.as_deref() == Some("handoff-io-settle-running") {
                        return Err(BridgeError::binding(
                            "task_running",
                            "still running".into(),
                            None,
                        ));
                    }
                    Ok(BridgeValue::from(Value::Null))
                }
                other => Err(BridgeError::value(format!("unexpected method {other}"))),
            }
        }
    }

    struct AbsentRemotePlugin {
        plugin_name: String,
        target: &'static str,
        remote_home: String,
        remote_root: String,
        disconnected: watch::Sender<bool>,
        retain_started: Arc<Notify>,
        retain_release: Arc<Notify>,
        wait_started: Arc<Notify>,
        wait_release: Arc<Notify>,
        kills: Arc<Mutex<Vec<String>>>,
    }

    impl rutis::host::DynPlugin for AbsentRemotePlugin {
        fn name(&self) -> &str {
            &self.plugin_name
        }

        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let remote_home = self.remote_home.clone();
            let remote_root = self.remote_root.clone();
            let disconnected = self.disconnected.clone();
            let retain_started = self.retain_started.clone();
            let retain_release = self.retain_release.clone();
            let wait_started = self.wait_started.clone();
            let wait_release = self.wait_release.clone();
            let kills = self.kills.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fileStorage@{target}")),
                    Arc::new(UnusedFsHost),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(DisconnectPlatform {
                        remote_home: remote_home.clone(),
                        remote_root: remote_root.clone(),
                        tasks: Arc::new(Mutex::new(HashMap::new())),
                        disconnected,
                        retain_started,
                        retain_release,
                        wait_started,
                        wait_release,
                        wait_calls: Arc::new(Mutex::new(HashMap::new())),
                        kills: kills.clone(),
                    }),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(AbsentPathDescribe {
                        target,
                        remote_home,
                        remote_root,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    struct Mounted {
        view: FiberView,
        disconnect: watch::Sender<bool>,
        retain_started: Arc<Notify>,
        retain_release: Arc<Notify>,
        wait_started: Arc<Notify>,
        wait_release: Arc<Notify>,
        home: String,
        kills: Arc<Mutex<Vec<String>>>,
    }

    async fn mount_absent(
        server: &RunningServer,
        target: &'static str,
        remote_root: &str,
    ) -> Mounted {
        let remote_home = format!("{remote_root}/home");
        let (disconnected, _) = watch::channel(false);
        let retain_started = Arc::new(Notify::new());
        let retain_release = Arc::new(Notify::new());
        let wait_started = Arc::new(Notify::new());
        let wait_release = Arc::new(Notify::new());
        let kills = Arc::new(Mutex::new(Vec::new()));
        let view = server.root().plugin(AbsentRemotePlugin {
            plugin_name: format!("absent-remote-{target}"),
            target,
            remote_home: remote_home.clone(),
            remote_root: remote_root.to_owned(),
            disconnected: disconnected.clone(),
            retain_started: retain_started.clone(),
            retain_release: retain_release.clone(),
            wait_started: wait_started.clone(),
            wait_release: wait_release.clone(),
            kills: kills.clone(),
        });
        wait_fiber_active(&view).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        envs.wait_target(
            &MountTarget::remote(target).unwrap(),
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("remote target mounted");
        Mounted {
            view,
            disconnect: disconnected,
            retain_started,
            retain_release,
            wait_started,
            wait_release,
            home: remote_home,
            kills,
        }
    }

    async fn create_session(client: &mut Client, home: &Home, envs: &[&str]) -> String {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": envs,
                    "permissionPolicy": {
                        "preset": "workspace-write",
                        "allowedTools": ["exec"]
                    }
                }),
            )
            .await;
        created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned()
    }

    async fn attach(client: &mut Client, session_id: &str) {
        let attached = client
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");
    }

    async fn mark_on_demand(client: &mut Client, session_id: &str, target: &str) {
        let marked = client
            .rpc(
                "session.env.attach",
                json!({"sessionId": session_id, "target": target, "onDemand": true}),
            )
            .await;
        assert!(marked.get("error").is_none(), "{marked}");
    }

    async fn submit(client: &mut Client, session_id: &str, text: &str) {
        let submitted = client
            .rpc(
                "session.submit",
                json!({"sessionId": session_id, "branchId": "main", "text": text}),
            )
            .await;
        assert!(submitted.get("error").is_none(), "{submitted}");
    }

    async fn idle(client: &mut Client, session_id: &str) {
        let idle = client
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await;
        assert!(idle.get("error").is_none(), "{idle}");
    }

    async fn wait_offline(client: &mut Client, target: &str) {
        client
            .next_notice(|msg| {
                msg["method"] == "session.notice"
                    && msg["params"]["source"] == "SessionEnvironments"
                    && msg["params"]["kind"] == "environments"
                    && msg["params"]["data"]["envs"]
                        .as_array()
                        .is_some_and(|envs| {
                            envs.iter()
                                .any(|entry| entry["target"] == target && entry["online"] == false)
                        })
            })
            .await;
    }

    async fn wait_exec_ended(client: &mut Client, task_id: &str) {
        client
            .next_notice(|msg| {
                msg["method"] == "session.event"
                    && msg["params"]["event"]["type"] == "exec"
                    && msg["params"]["event"]["name"] == "ended"
                    && msg["params"]["event"]["data"]["task_id"] == task_id
            })
            .await;
    }

    async fn wait_turn_start(client: &mut Client) {
        client
            .next_notice(|msg| {
                msg["method"] == "session.event"
                    && msg["params"]["event"]["type"] == "turn"
                    && msg["params"]["event"]["name"] == "start"
            })
            .await;
    }

    fn output_dir(remote_home: &str, session_id: &str) -> String {
        format!("{remote_home}/.dim/exec/{session_id}")
    }

    async fn last_tool_result(
        server: &RunningServer,
        session_id: &str,
    ) -> (bool, String, Option<Value>) {
        let events = chain_events(&live_session(server, session_id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let (_, failed, text, structured) = results.last().expect("tool result");
        (
            *failed,
            text.as_str().to_owned(),
            structured.as_ref().cloned(),
        )
    }

    async fn started_task(server: &RunningServer, session_id: &str, command: &str) -> String {
        let events = chain_events(&live_session(server, session_id), "main", ..)
            .await
            .unwrap();
        events
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::ExecStarted(data) if data.description == command => {
                    Some(data.task_id.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no exec/started for {command}"))
    }

    async fn ended_data(
        server: &RunningServer,
        session_id: &str,
        task_id: &str,
    ) -> dim_agent_types::ExecEndedData {
        let events = chain_events(&live_session(server, session_id), "main", ..)
            .await
            .unwrap();
        events
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::ExecEnded(data) if data.task_id == task_id => Some(data.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no exec/ended for {task_id}"))
    }

    fn result_text(result: &dim_agent_types::ToolResult) -> String {
        match &result.content {
            ToolContent::Text(text) => text.as_str().to_owned(),
            ToolContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| block.text())
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    fn assert_disconnect_text(text: &str, target: &str, on_demand: bool) {
        assert!(
            text.contains("its outcome is unknown"),
            "the result says the outcome is unknown: {text}"
        );
        for forbidden in [
            "was stopped",
            "retry it",
            "branch is closing",
            "execution owner unloaded",
        ] {
            assert!(
                !text.contains(forbidden),
                "unexpected `{forbidden}` after a disconnect: {text}"
            );
        }
        assert!(
            text.contains("check the result before deciding to repeat it"),
            "the result asks for a check before repeating: {text}"
        );
        assert!(
            text.contains(&format!("Environment `{target}`")),
            "the result names the environment: {text}"
        );
        if on_demand {
            assert!(
                text.contains("Do not ask the user to reconnect")
                    && text.contains("start it per the host's instructions"),
                "an on-demand environment keeps its own wording: {text}"
            );
            assert!(
                !text.contains("ask the user to reconnect or switch"),
                "an on-demand environment must not ask for a reconnect: {text}"
            );
        } else {
            assert!(
                text.contains("ask the user to reconnect or switch environments"),
                "a regular environment keeps its reconnect wording: {text}"
            );
        }
    }

    fn wake_contains(requests: &CapturedRequests, task_id: &str, phrase: &str) -> bool {
        let requests = requests.lock().unwrap();
        requests.iter().any(|request| {
            let text = serde_json::to_string(&**request).unwrap();
            text.contains("<dim-notification") && text.contains(task_id) && text.contains(phrase)
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_while_retaining_output_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let retain_root = format!("/nonexistent-retain-{}", uuid::Uuid::new_v4());
        let retain = mount_absent(&server, "remote-retain", &retain_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-retain"]).await;
        attach(&mut client, &session_id).await;

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "retain-dropped",
                    "title": "Retain dropped",
                    "env": "remote-retain",
                    "runInBackground": true
                }),
            )],
            vec![],
        ]);
        submit(&mut client, &session_id, "retain during handover").await;
        tokio::time::timeout(WAIT_TIMEOUT, retain.retain_started.notified())
            .await
            .expect("the output path was reached");
        retain.disconnect.send_replace(true);
        idle(&mut client, &session_id).await;

        let (failed, text, structured) = last_tool_result(&server, &session_id).await;
        assert!(failed, "{text}");
        assert_disconnect_text(&text, "remote-retain", false);
        assert_eq!(
            structured.as_ref().expect("structured content")["code"],
            "env_offline"
        );
        assert!(
            !chain_events(&live_session(&server, &session_id), "main", ..)
                .await
                .unwrap()
                .iter()
                .any(|event| matches!(
                    &event.kind,
                    EventKind::ExecStarted(data) if data.description == "retain-dropped"
                )),
            "a command that was never registered must not enter the running list"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_while_retaining_foreground_output_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let retain_root = format!("/nonexistent-retain-on-{}", uuid::Uuid::new_v4());
        let retain = mount_absent(&server, "remote-retain-on", &retain_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-retain-on"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "remote-retain-on").await;

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "retain-dropped-fg",
                    "title": "Retain dropped foreground",
                    "env": "remote-retain-on"
                }),
            )],
            vec![],
        ]);
        submit(&mut client, &session_id, "retain during foreground handoff").await;
        tokio::time::timeout(WAIT_TIMEOUT, retain.retain_started.notified())
            .await
            .expect("the foreground output path was reached");
        retain.disconnect.send_replace(true);
        idle(&mut client, &session_id).await;

        let (failed, text, structured) = last_tool_result(&server, &session_id).await;
        assert!(failed, "{text}");
        assert_disconnect_text(&text, "remote-retain-on", true);
        assert_eq!(
            structured.as_ref().expect("structured content")["code"],
            "env_offline"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_before_registration_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let adopt_root = format!("/nonexistent-adopt-{}", uuid::Uuid::new_v4());
        let adopt = mount_absent(&server, "remote-adopt", &adopt_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-adopt"]).await;
        attach(&mut client, &session_id).await;

        let mut hold = hold_start(Path::new(&output_dir(&adopt.home, &session_id)));
        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "adopt-dropped",
                    "title": "Adopt dropped",
                    "env": "remote-adopt",
                    "runInBackground": true
                }),
            )],
            vec![],
        ]);
        submit(&mut client, &session_id, "disconnect before registration").await;
        tokio::time::timeout(WAIT_TIMEOUT, hold.arrived())
            .await
            .expect("the adopt pause was reached");
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, adopt.view.dispose())
            .await
            .expect("dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        wait_offline(&mut client, "remote-adopt").await;
        drop(hold);
        idle(&mut client, &session_id).await;

        let (failed, text, structured) = last_tool_result(&server, &session_id).await;
        assert!(failed, "{text}");
        assert_disconnect_text(&text, "remote-adopt", false);
        assert_eq!(
            structured.as_ref().expect("structured content")["code"],
            "env_offline"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_before_foreground_registration_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let adopt_root = format!("/nonexistent-adopt-on-{}", uuid::Uuid::new_v4());
        let adopt = mount_absent(&server, "remote-adopt-on", &adopt_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-adopt-on"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "remote-adopt-on").await;

        let mut hold = hold_start(Path::new(&output_dir(&adopt.home, &session_id)));
        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "adopt-dropped-fg",
                    "title": "Adopt dropped foreground",
                    "env": "remote-adopt-on"
                }),
            )],
            vec![],
        ]);
        submit(
            &mut client,
            &session_id,
            "disconnect before foreground registration",
        )
        .await;
        tokio::time::timeout(WAIT_TIMEOUT, hold.arrived())
            .await
            .expect("the foreground adopt pause was reached");
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, adopt.view.dispose())
            .await
            .expect("dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        wait_offline(&mut client, "remote-adopt-on").await;
        drop(hold);
        idle(&mut client, &session_id).await;

        let (failed, text, structured) = last_tool_result(&server, &session_id).await;
        assert!(failed, "{text}");
        assert_disconnect_text(&text, "remote-adopt-on", true);
        assert_eq!(
            structured.as_ref().expect("structured content")["code"],
            "env_offline"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_while_running_reports_unknown_outcome() {
        let home = Home::new();
        let (model, requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let drop_root = format!("/nonexistent-drop-{}", uuid::Uuid::new_v4());
        let dropped = mount_absent(&server, "remote-drop", &drop_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-drop"]).await;
        attach(&mut client, &session_id).await;

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "bg-dropped",
                    "title": "Background drop",
                    "env": "remote-drop",
                    "runInBackground": true
                }),
            )],
            vec![],
        ]);
        submit(&mut client, &session_id, "background disconnect").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, "bg-dropped").await;
        client.notices.clear();
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, dropped.view.dispose())
            .await
            .expect("dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        wait_offline(&mut client, "remote-drop").await;
        dropped.disconnect.send_replace(true);
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &session_id, &task_id).await;
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        let text = result_text(&ended.result);
        assert_disconnect_text(&text, "remote-drop", false);
        assert!(text.contains(&task_id), "the result names the task: {text}");
        assert!(
            text.contains(&format!("{}/", output_dir(&dropped.home, &session_id))),
            "the result names the output path: {text}"
        );
        assert_eq!(
            ended
                .result
                .structured_content
                .as_ref()
                .expect("structured content")["status"],
            "failed"
        );
        wait_turn_start(&mut client).await;
        idle(&mut client, &session_id).await;
        assert!(
            wake_contains(&requests, &task_id, "its outcome is unknown"),
            "the completion notice carries the disconnect result"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_while_foreground_running_reports_unknown_outcome() {
        let home = Home::new();
        let (model, requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let drop_root = format!("/nonexistent-drop-on-{}", uuid::Uuid::new_v4());
        let dropped = mount_absent(&server, "remote-drop-on", &drop_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-drop-on"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "remote-drop-on").await;

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "bg-dropped-fg",
                    "title": "Background drop foreground",
                    "env": "remote-drop-on"
                }),
            )],
            vec![],
        ]);
        submit(
            &mut client,
            &session_id,
            "foreground handoff then background disconnect",
        )
        .await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, "bg-dropped-fg").await;
        client.notices.clear();
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, dropped.view.dispose())
            .await
            .expect("dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        wait_offline(&mut client, "remote-drop-on").await;
        dropped.disconnect.send_replace(true);
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &session_id, &task_id).await;
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        let text = result_text(&ended.result);
        assert_disconnect_text(&text, "remote-drop-on", true);
        assert!(text.contains(&task_id), "the result names the task: {text}");
        assert!(
            text.contains(&format!("{}/", output_dir(&dropped.home, &session_id))),
            "the result names the output path: {text}"
        );
        assert_eq!(
            ended
                .result
                .structured_content
                .as_ref()
                .expect("structured content")["status"],
            "failed"
        );
        wait_turn_start(&mut client).await;
        idle(&mut client, &session_id).await;
        assert!(
            wake_contains(&requests, &task_id, "its outcome is unknown"),
            "the completion notice carries the disconnect result"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remount_before_registration_reports_unknown_outcome() {
        use dim_agent_capabilities::environment::RemotePlatformClient;
        let home = Home::new();
        let command = "printf applied >> effect";
        let (model, _requests) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        let dir = home.0.join(".dim/exec").join(&session_id);
        let mut hold = hold_start(&dir);
        submit(&mut client, &session_id, "start on original endpoint").await;
        tokio::time::timeout(WAIT_TIMEOUT, hold.arrived())
            .await
            .expect("adopt reached");
        let task_path = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let host_task_id = task_path.file_stem().unwrap().to_str().unwrap().to_owned();
        let target = MountTarget::remote("worker-a").unwrap();
        let original = RemotePlatformClient::resolve(server.root(), &target).unwrap();
        let prior = original
            .wait(
                &WaitRequest {
                    task_id: host_task_id,
                    timeout_ms: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(prior.exit_code, Some(0));
        assert_eq!(
            std::fs::read_to_string(home.worker_a().join("effect")).unwrap(),
            "applied"
        );
        tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, task)
            .await
            .unwrap()
            .unwrap();
        wait_offline(&mut client, "worker-a").await;
        let (next, next_task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let replacement = RemotePlatformClient::resolve(server.root(), &target).unwrap();
        assert!(!original.same_dispatch(&replacement));
        drop(hold);
        idle(&mut client, &session_id).await;
        let (failed, text, _) = last_tool_result(&server, &session_id).await;
        assert!(failed, "the handoff reports an unknown outcome: {text}");
        assert_disconnect_text(&text, "worker-a", false);
        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        assert!(
            !events
                .iter()
                .any(|event| matches!(&event.kind, EventKind::ExecStarted(_))),
            "a remounted environment registers no task"
        );
        tokio::time::timeout(WAIT_TIMEOUT, next.dispose())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, next_task)
            .await
            .unwrap()
            .unwrap();
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_disconnect_reports_unknown_outcome() {
        close_remote(false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn platform_unload_reports_unknown_outcome() {
        close_remote(true).await;
    }

    async fn close_remote(unload: bool) {
        use dim_agent_capabilities::workspace_tools::background::{BackgroundExec, WAKE_TASK_TAG};
        use dim_endpoint::mount_endpoint_plugins;
        let home = Home::new();
        let command = "mkfifo gate && read value <gate";
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let config =
            EndpointConfig::remote("worker-a", vec![home.worker_a()], Some(home.0.clone()))
                .unwrap();
        let root = rutis::Ctx::root().unwrap();
        root.provide(rutis_bridge::LocalId(config.peer_id().unwrap()))
            .unwrap();
        let mounted = mount_endpoint_plugins(&root, &config).await.unwrap();
        let (local, remote) = memory::pair();
        let peer = root.plugin(rutis_bridge::Session::new(remote));
        let local_view = server.root().plugin(rutis_bridge::Session::new(local));
        wait_fiber_active(&peer).await;
        wait_fiber_active(&local_view).await;
        server
            .service::<ExecutionEnvironments>()
            .unwrap()
            .wait_target(
                &config.target,
                &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
                WAIT_TIMEOUT,
            )
            .await
            .unwrap();
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        submit(&mut client, &session_id, "disconnect remote").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, command).await;
        let session = live_session(&server, &session_id);
        let owner = session
            .line("main")
            .and_then(|line| line.service::<BackgroundExec>())
            .unwrap();
        if unload {
            tokio::time::timeout(WAIT_TIMEOUT, mounted.dispose())
                .await
                .unwrap();
            wait_offline(&mut client, "worker-a").await;
        } else {
            tokio::time::timeout(WAIT_TIMEOUT, peer.dispose())
                .await
                .unwrap()
                .unwrap();
        }
        let done = owner.wait(task_id.clone(), 15000).await.unwrap();
        idle(&mut client, &session_id).await;
        let text = result_text(&done.result);
        let events = chain_events(&session, "main", ..).await.unwrap();
        let ends = events
            .iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::ExecEnded(data) if data.task_id == task_id)
            })
            .count();
        let tag = format!("{WAKE_TASK_TAG}{task_id}");
        let notifications = events
            .iter()
            .filter(|event| {
                event
                    .tags
                    .iter()
                    .flatten()
                    .any(|candidate| candidate == &tag)
            })
            .count();
        if unload {
            let _ = peer.dispose().await;
        }
        let _ = local_view.dispose().await;
        let _ = root.shutdown().await;
        server.shutdown();
        server.join().await.unwrap();
        assert_eq!(ends, 1);
        assert_eq!(notifications, 1, "{text}");
        assert_disconnect_text(&text, "worker-a", false);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn user_stop_of_remote_background_task_stays_cancelled_without_a_notice() {
        use dim_agent_capabilities::workspace_tools::background::WAKE_TASK_TAG;
        let home = Home::new();
        let command = "mkfifo gate && read value <gate";
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        submit(&mut client, &session_id, "stop the remote task").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, command).await;
        let params = json!({"sessionId": session_id, "branchId": "main", "taskId": task_id});
        let stopped = client.rpc("session.exec.stop", params).await;
        assert_eq!(stopped["result"]["status"], "cancelled", "{stopped}");
        let ended = ended_data(&server, &session_id, &task_id).await;
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Cancelled);
        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let tag = format!("{WAKE_TASK_TAG}{task_id}");
        assert!(
            !events.iter().any(|event| event
                .tags
                .iter()
                .flatten()
                .any(|candidate| candidate == &tag)),
            "a user stop sends no completion notice"
        );
        tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, task)
            .await
            .unwrap()
            .unwrap();
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_bridge_close_settles_cleanup() {
        use dim_agent_capabilities::workspace_tools::background::{BackgroundExec, WAKE_TASK_TAG};
        let home = Home::new();
        let command = "mkfifo gate && read value <gate";
        let (model, requests) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "worker-a").await;
        submit(&mut client, &session_id, "run then disconnect").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, command).await;
        let session = live_session(&server, &session_id);
        let owner = session
            .line("main")
            .and_then(|line| line.service::<BackgroundExec>())
            .unwrap();
        let branch = json!({"sessionId": session_id, "branchId": "main"});
        let params = json!({"sessionId": session_id, "branchId": "main", "taskId": task_id});
        let before = client.rpc("session.exec.pending", branch.clone()).await;
        assert_eq!(
            before["result"]["tasks"].as_array().unwrap().len(),
            1,
            "{before}"
        );
        assert!(session.in_use().is_some());
        client.notices.clear();
        let waiting = owner.wait(task_id.clone(), 15000);
        tokio::pin!(waiting);
        tokio::select! {
            biased;
            premature = &mut waiting => panic!("task ended before the disconnect: {premature:?}"),
            _ = tokio::task::yield_now() => {}
        }
        let (closed, done, joined) = tokio::join!(
            tokio::time::timeout(WAIT_TIMEOUT, view.dispose()),
            tokio::time::timeout(WAIT_TIMEOUT, &mut waiting),
            tokio::time::timeout(WAIT_TIMEOUT, task),
        );
        closed.expect("dispose timed out").expect("dispose failed");
        let done = done.expect("wait timed out").expect("wait failed");
        joined
            .expect("endpoint task timed out")
            .expect("endpoint task failed");
        let text = result_text(&done.result);
        wait_exec_ended(&mut client, &task_id).await;
        assert_disconnect_text(&text, "worker-a", true);
        wait_turn_start(&mut client).await;
        idle(&mut client, &session_id).await;
        let terminal = serde_json::to_value(&done).unwrap();
        let stopped = client.rpc("session.exec.stop", params.clone()).await;
        assert_eq!(stopped["result"], terminal);
        assert_eq!(
            serde_json::to_value(owner.wait(task_id.clone(), 0).await.unwrap()).unwrap(),
            terminal
        );
        let output = client.rpc("session.exec.output", params).await;
        assert_eq!(
            output["error"]["data"]["appError"], "exec_task_unknown",
            "{output}"
        );
        let after = client.rpc("session.exec.pending", branch.clone()).await;
        assert_eq!(after["result"]["tasks"], json!([]), "{after}");
        let finished = client.rpc("session.exec.finished", branch).await;
        assert_eq!(
            finished["result"]["tasks"].as_array().unwrap().len(),
            1,
            "{finished}"
        );
        let events = chain_events(&session, "main", ..).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&event.kind, EventKind::ExecEnded(data) if data.task_id == task_id))
                .count(),
            1
        );
        let tag = format!("{WAKE_TASK_TAG}{task_id}");
        assert_eq!(
            events
                .iter()
                .filter(|event| event
                    .tags
                    .iter()
                    .flatten()
                    .any(|candidate| candidate == &tag))
                .count(),
            1
        );
        assert!(wake_contains(&requests, &task_id, "its outcome is unknown"));
        assert!(
            session.unload_if_idle().await.unwrap(),
            "session hold leaked"
        );
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupt_while_retaining_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({
                    "command": "retain-dropped-cancel",
                    "env": "worker-a",
                    "runInBackground": true
                }),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let remote = mount_absent(&server, "worker-a", &home.worker_a().to_string_lossy()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "worker-a").await;
        submit(&mut client, &session_id, "interrupt handoff").await;
        tokio::time::timeout(WAIT_TIMEOUT, remote.retain_started.notified())
            .await
            .unwrap();
        let line = live_session(&server, &session_id)
            .line("main")
            .unwrap()
            .context();
        let sequence = line.interrupt("interrupt handoff".into()).unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, line.wait_dispatched(sequence))
            .await
            .unwrap()
            .unwrap();
        remote.disconnect.send_replace(true);
        idle(&mut client, &session_id).await;
        let (failed, text, _) = last_tool_result(&server, &session_id).await;
        server.shutdown();
        server.join().await.unwrap();
        assert!(failed);
        assert_disconnect_text(&text, "worker-a", true);
    }

    async fn stop_unload_case(command: &str) {
        let home = Home::new();
        let (model, requests) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let remote = mount_absent(&server, "worker-a", &home.worker_a().to_string_lossy()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        submit(&mut client, &session_id, "stop while unloading").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, command).await;
        tokio::time::timeout(WAIT_TIMEOUT, remote.wait_started.notified())
            .await
            .expect("the first wait was reached");
        let owner = live_session(&server, &session_id)
            .line("main")
            .and_then(|line| line.service::<BackgroundExec>())
            .unwrap();
        let stop = owner.stop(task_id.clone());
        tokio::pin!(stop);
        tokio::select! {
            biased;
            _ = &mut stop => panic!("stop settled before the remote wait was released"),
            _ = tokio::task::yield_now() => {}
        }
        remote.wait_release.notify_one();
        let stopped = if command == "stop-unload-probe-pending" {
            tokio::time::timeout(WAIT_TIMEOUT, remote.wait_started.notified())
                .await
                .unwrap();
            let pending = tokio::time::timeout(WAIT_TIMEOUT, &mut stop).await;
            remote.wait_release.notify_one();
            assert!(
                matches!(
                    pending,
                    Ok(Err(
                        dim_agent_capabilities::workspace_tools::background::TaskError::Running
                    ))
                ),
                "stop must reply while the second wait is still held"
            );
            owner.wait(task_id.clone(), 15000).await.unwrap()
        } else {
            stop.await.expect("stop returned a terminal")
        };
        assert_eq!(stopped.status, dim_agent_types::ExecStatus::Failed);
        let text = result_text(&stopped.result);
        assert_disconnect_text(&text, "worker-a", false);
        assert!(!text.to_lowercase().contains("cancel"), "{text}");
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &session_id, &task_id).await;
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        assert_eq!(result_text(&ended.result), text);
        wait_turn_start(&mut client).await;
        idle(&mut client, &session_id).await;
        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&event.kind, EventKind::ExecEnded(data) if data.task_id == task_id))
                .count(),
            1
        );
        let tag = format!("{WAKE_TASK_TAG}{task_id}");
        assert_eq!(
            events
                .iter()
                .filter(|event| event
                    .tags
                    .iter()
                    .flatten()
                    .any(|candidate| candidate == &tag))
                .count(),
            1
        );
        assert!(wake_contains(&requests, &task_id, "its outcome is unknown"));
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_while_unloading_reports_unknown_outcome_on_the_first_wait() {
        stop_unload_case("stop-unload-first").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_while_unloading_reports_unknown_outcome_on_the_second_cancelled_wait() {
        stop_unload_case("stop-unload-second-cancelled").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_while_unloading_reports_unknown_outcome_on_the_second_failed_wait() {
        stop_unload_case("stop-unload-second-failed").await;
    }

    async fn handoff_case(command: &str, immediate: bool, on_demand: bool) {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({
                    "command": command, "title": "Handoff",
                    "runInBackground": immediate, "env": "worker-a"
                }),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let remote = mount_absent(&server, "worker-a", &home.worker_a().to_string_lossy()).await;
        let mut client = Client::connect(&server).await;
        let sid = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &sid).await;
        if on_demand {
            mark_on_demand(&mut client, &sid, "worker-a").await;
        }
        let mut hold = command
            .starts_with("handoff-close")
            .then(|| hold_start(Path::new(&output_dir(&remote.home, &sid))));
        submit(&mut client, &sid, "handoff").await;
        let session = live_session(&server, &sid);
        let line = session.line("main").unwrap();
        if let Some(gate) = hold.as_mut() {
            tokio::time::timeout(WAIT_TIMEOUT, gate.arrived())
                .await
                .unwrap();
            let event = line
                .timeline()
                .append(
                    EventKind::StopInterrupt(dim_agent_types::StopInterruptData {
                        reason: "closing during handoff".into(),
                        scope: dim_agent_types::InterruptScope::Branch,
                    })
                    .into(),
                )
                .unwrap();
            tokio::time::timeout(WAIT_TIMEOUT, line.context().wait_dispatched(event.sequence))
                .await
                .unwrap()
                .unwrap();
        } else if command.starts_with("retain-success-cancel") {
            tokio::time::timeout(WAIT_TIMEOUT, remote.retain_started.notified())
                .await
                .unwrap();
            let seq = line
                .context()
                .interrupt("interrupt during retention".into())
                .unwrap();
            tokio::time::timeout(WAIT_TIMEOUT, line.context().wait_dispatched(seq))
                .await
                .unwrap()
                .unwrap();
            remote.retain_release.notify_one();
        }
        drop(hold);
        idle(&mut client, &sid).await;
        let events = chain_events(&session, "main", ..).await.unwrap();
        let results = tool_results(&events);
        server.shutdown();
        server.join().await.unwrap();
        assert_eq!(results.len(), 1, "{results:?}");
        let (_, failed, text, fields) = &results[0];
        assert!(*failed, "{text}");
        assert!(
            !events.iter().any(|event| matches!(
                &event.kind,
                EventKind::ExecStarted(_) | EventKind::ExecEnded(_)
            )),
            "{text}"
        );
        if command == "retain-success-cancel-healthy" {
            assert_eq!(text, "Tool execution cancelled.");
        } else if command == "handoff-io-healthy" {
            assert!(text.contains("exec output offload failed"), "{text}");
            assert_eq!(
                fields.as_ref().unwrap()["code"],
                "exec_output_offload_failed"
            );
        } else if matches!(
            command,
            "handoff-io-kill-refused" | "handoff-io-settle-running"
        ) {
            assert!(text.contains("exec output offload failed"), "{text}");
            assert!(
                text.contains("The command in environment `worker-a` was not confirmed to stop."),
                "{text}"
            );
            assert!(text.contains("its outcome is unknown"), "{text}");
            assert!(text.contains("may still be running"), "{text}");
            assert!(!text.contains("Tool execution cancelled."), "{text}");
            assert!(!text.to_lowercase().contains("disconnect"), "{text}");
            assert!(!text.to_lowercase().contains("reconnect"), "{text}");
            assert_ne!(fields.as_ref().unwrap()["code"], "env_offline");
        } else {
            assert!(*remote.disconnect.borrow(), "kill did not observe the loss");
            assert_disconnect_text(text, "worker-a", on_demand);
            assert_eq!(fields.as_ref().unwrap()["code"], "env_offline");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_then_lost_kill() {
        handoff_case("handoff-io-lost", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_then_lost_kill_after_foreground_wait() {
        handoff_case("handoff-io-lost", false, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_healthy_cleanup() {
        handoff_case("handoff-io-healthy", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_after_refused_stop_reports_unknown() {
        handoff_case("handoff-io-kill-refused", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_after_settle_running_reports_unknown() {
        handoff_case("handoff-io-settle-running", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_successful_retention_then_interrupted_lost_kill() {
        handoff_case("retain-success-cancel", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_successful_retention_then_interrupted_healthy() {
        handoff_case("retain-success-cancel-healthy", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_successful_retention_then_interrupted_lost_kill_no_terminal() {
        handoff_case("retain-success-cancel-missing", true, true).await;
    }

    const RETAIN_RACE_ROUNDS: usize = 64;

    struct StopGuard {
        path: PathBuf,
        armed: bool,
    }
    impl StopGuard {
        fn new(path: PathBuf) -> Self {
            Self { path, armed: true }
        }
        fn disarm(&mut self) {
            self.armed = false;
        }
    }
    impl Drop for StopGuard {
        fn drop(&mut self) {
            if !self.armed {
                return;
            }
            let Ok(text) = std::fs::read_to_string(&self.path) else {
                return;
            };
            let Ok(pid) = text.trim().parse::<u32>() else {
                return;
            };
            let _ = std::process::Command::new("kill")
                .arg("-9")
                .arg(pid.to_string())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            let _ = std::fs::remove_file(&self.path);
        }
    }
    async fn stopped_pid(path: &Path) -> u32 {
        tokio::time::timeout(WAIT_TIMEOUT, async {
            loop {
                if let Ok(text) = std::fs::read_to_string(path)
                    && let Ok(pid) = text.trim().parse::<u32>()
                {
                    return pid;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the command writes its pid")
    }
    fn process_alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    async fn retained_handoff_stop_race(env: &str, remote: bool) {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model, false).await;
        let mounted = if remote {
            Some(mount_absent(&server, "worker-a", &home.worker_a().to_string_lossy()).await)
        } else {
            None
        };
        let mut client = Client::connect(&server).await;
        let envs: &[&str] = if remote {
            &["local", "worker-a"]
        } else {
            &["local"]
        };
        let sid = create_session(&mut client, &home, envs).await;
        attach(&mut client, &sid).await;
        let session = live_session(&server, &sid);
        let line = session.line("main").unwrap();
        let registry = session.session_service::<ToolRegistry>().unwrap();
        let declarations = registry.declarations();
        let adoption = registry
            .adopt(server.root(), declarations.tools, declarations.sources)
            .unwrap()
            .adoption;
        let background = line.service::<BackgroundExec>().unwrap();
        let prefix = format!("dim-retain-race-{}", uuid::Uuid::new_v4());
        for round in 0..RETAIN_RACE_ROUNDS {
            let pid_path = home
                .local_dir()
                .join(format!("dim-stop-{prefix}-{round}.pid"));
            let command = if remote {
                format!("sleep 60 # {prefix}-{round}")
            } else {
                format!(
                    "echo $$ > {}; exec sleep 60 # {prefix}-{round}",
                    pid_path.display()
                )
            };
            let mut guard = StopGuard::new(pid_path.clone());
            let mut hold = hold_retain(&prefix);
            let stop = CancellationToken::new();
            let call = ToolCall {
                id: format!("race-call-{round}"),
                name: "exec".into(),
                input: json!({
                    "command": command,
                    "runInBackground": true,
                    "env": env,
                })
                .as_object()
                .unwrap()
                .clone(),
            };
            let context = ToolExecutionContext {
                turn_id: format!("race-turn-{round}"),
                request_id: format!("race-request-{round}"),
                branch_id: line.id().to_owned(),
                env_cwd: None,
            };
            let task = tokio::spawn({
                let registry = registry.clone();
                let adoption = adoption.clone();
                let cancelled = cancelled_on(&stop);
                async move {
                    registry
                        .run(
                            RunCall {
                                adoption,
                                call,
                                caller: context,
                            },
                            cancelled,
                        )
                        .await
                }
            });
            tokio::time::timeout(WAIT_TIMEOUT, hold.arrived())
                .await
                .expect("the retention result is reached");
            let pid = if remote {
                None
            } else {
                Some(stopped_pid(&pid_path).await)
            };
            stop.cancel();
            drop(hold);
            let result = tokio::time::timeout(WAIT_TIMEOUT, task)
                .await
                .expect("the handoff settles")
                .expect("the tool call does not panic")
                .expect("the tool call answers");
            if result.is_error != Some(true) || result_text(&result) != "Tool execution cancelled."
            {
                if let Some(task_id) = result
                    .structured_content
                    .as_ref()
                    .and_then(|fields| fields.get("taskId"))
                    .and_then(Value::as_str)
                {
                    let _ = background.stop(task_id.to_owned()).await;
                }
                panic!("round {round}: the dispatched stop was missed: {result:?}");
            }
            if let Some(pid) = pid {
                assert!(
                    !process_alive(pid),
                    "round {round}: the stopped command is still running (pid {pid})"
                );
                guard.disarm();
                let _ = std::fs::remove_file(&pid_path);
            }
            if let Some(mounted) = &mounted {
                let kills = mounted.kills.lock().unwrap();
                assert!(
                    kills
                        .iter()
                        .any(|killed| killed.contains(&format!("{prefix}-{round}"))),
                    "round {round}: the remote stop was not sent: {kills:?}"
                );
            }
        }
        let events = chain_events(&session, "main", ..).await.unwrap();
        assert!(
            !events.iter().any(|event| matches!(
                &event.kind,
                EventKind::ExecStarted(_) | EventKind::ExecEnded(_)
            )),
            "a stopped handoff wrote an exec terminal"
        );
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test]
    async fn a_dispatched_stop_during_local_retention_is_never_missed() {
        retained_handoff_stop_race("local", false).await;
    }

    #[tokio::test]
    async fn a_dispatched_stop_during_remote_retention_is_never_missed() {
        retained_handoff_stop_race("worker-a", true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closing_handoff_lost_kill_reports_unknown_outcome() {
        handoff_case("handoff-close-lost", true, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closing_handoff_lost_kill_reports_unknown_outcome_no_terminal() {
        handoff_case("handoff-close-missing", true, false).await;
    }

    async fn shell_background_disconnect(on_demand: bool) {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "execute",
                json!({"command": "sleep 30", "title": "Shell background", "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, true).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": ["local", "worker-a"],
                    "defaultEnv": "local",
                    "toolMode": "shell",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        let sid = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned();
        attach(&mut client, &sid).await;
        if on_demand {
            mark_on_demand(&mut client, &sid, "worker-a").await;
        }
        run_turn(&mut client, &sid, "background shell").await;
        let task_id = started_task(&server, &sid, "sleep 30").await;
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
            .await
            .expect("remote dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &sid, &task_id).await;
        server.shutdown();
        server.join().await.unwrap();
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        let text = result_text(&ended.result);
        assert_disconnect_text(&text, "worker-a", on_demand);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_demand_shell_background_disconnect_keeps_on_demand_wording() {
        shell_background_disconnect(true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_shell_background_disconnect_keeps_offline_wording() {
        shell_background_disconnect(false).await;
    }

    async fn shell_background_uses_current_on_demand(
        initial: bool,
        current: bool,
        immediate: bool,
    ) {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), true).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": ["local", {"target": "worker-a", "cwd": home.worker_a(), "onDemand": initial}],
                    "defaultEnv": "local",
                    "toolMode": "shell",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        let sid = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned();
        attach(&mut client, &sid).await;
        model.push_turn(vec![
            vec![(
                "execute",
                json!({"command": "export DIM_REVIEW3=alive; printf ready", "env": "worker-a"}),
            )],
            vec![],
        ]);
        run_turn(&mut client, &sid, "open remote shell").await;
        let (failed, text, _) = last_tool_result(&server, &sid).await;
        assert!(!failed && text.contains("ready"), "{text}");
        if initial != current {
            if initial {
                let detached = client
                    .rpc(
                        "session.env.detach",
                        json!({"sessionId": sid, "target": "worker-a"}),
                    )
                    .await;
                assert!(detached.get("error").is_none(), "{detached}");
            }
            let updated = client
                .rpc(
                    "session.env.attach",
                    json!({
                        "sessionId": sid,
                        "target": "worker-a",
                        "cwd": home.worker_a(),
                        "onDemand": current
                    }),
                )
                .await;
            let env = updated["result"]["envs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|env| env["target"] == "worker-a")
                .unwrap();
            assert_eq!(env["onDemand"], current, "{updated}");
            assert_eq!(env["online"], true, "{updated}");
        }
        model.push_turn(vec![
            vec![(
                "execute",
                json!({"command": "printf '%s' \"$DIM_REVIEW3\"", "env": "worker-a"}),
            )],
            vec![],
        ]);
        run_turn(&mut client, &sid, "the shell survived the mark change").await;
        let (failed, text, _) = last_tool_result(&server, &sid).await;
        assert!(
            !failed && text.contains("alive"),
            "the shell was recreated: {text}"
        );
        let command = "mkfifo gate && read value <gate";
        model.push_turn(vec![
            vec![(
                "execute",
                json!({
                    "command": command,
                    "env": "worker-a",
                    "runInBackground": immediate,
                    "timeoutMs": 10
                }),
            )],
            vec![],
        ]);
        run_turn(&mut client, &sid, "run on the existing shell").await;
        let task_id = started_task(&server, &sid, command).await;
        tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
            .await
            .expect("remote dispose timed out")
            .expect("dispose failed");
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &sid, &task_id).await;
        server.shutdown();
        server.join().await.unwrap();
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        assert_disconnect_text(&result_text(&ended.result), "worker-a", current);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shell_background_uses_new_on_demand_after_mark_added() {
        shell_background_uses_current_on_demand(false, true, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shell_background_uses_new_offline_after_mark_removed() {
        shell_background_uses_current_on_demand(true, false, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shell_background_foreground_uses_new_on_demand() {
        shell_background_uses_current_on_demand(false, true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_registered_stop_lost_kill_no_terminal() {
        stop_unload_case("stop-unload-probe-missing").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_registered_stop_replies_before_second_wait_finishes() {
        stop_unload_case("stop-unload-probe-pending").await;
    }

    async fn foreground_cancel_case(
        command: &str,
        on_demand: bool,
    ) -> (bool, String, Option<Value>) {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({
                    "command": command,
                    "title": "Foreground cancel",
                    "env": "worker-a"
                }),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let remote = mount_absent(&server, "worker-a", &home.worker_a().to_string_lossy()).await;
        let mut client = Client::connect(&server).await;
        let sid = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &sid).await;
        if on_demand {
            mark_on_demand(&mut client, &sid, "worker-a").await;
        }
        submit(&mut client, &sid, "cancel foreground").await;
        tokio::time::timeout(WAIT_TIMEOUT, remote.wait_started.notified())
            .await
            .expect("foreground wait started");
        remote.wait_release.notify_one();
        idle(&mut client, &sid).await;
        let result = last_tool_result(&server, &sid).await;
        server.shutdown();
        server.join().await.unwrap();
        result
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn foreground_interrupt_then_disconnect_reports_unknown_outcome() {
        for (command, on_demand) in [
            ("fg-cancel-disconnect", false),
            ("fg-cancel-disconnect", true),
            ("fg-cancel-wait-disconnect", false),
        ] {
            let (failed, text, structured) = foreground_cancel_case(command, on_demand).await;
            assert!(failed, "{command}: {text}");
            assert_disconnect_text(&text, "worker-a", on_demand);
            assert!(!text.contains("Tool execution cancelled."), "{text}");
            let fields = structured.as_ref().expect("structured content");
            assert_eq!(fields["code"], "env_offline", "{fields}");
            assert_eq!(fields["env"], "worker-a", "{fields}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn foreground_interrupt_with_unconfirmed_stop_reports_unknown_outcome() {
        let (failed, text, structured) =
            foreground_cancel_case("fg-cancel-wait-missing", false).await;
        assert!(failed, "{text}");
        assert!(
            text.contains("The command in environment `worker-a` was not confirmed to stop."),
            "{text}"
        );
        assert!(text.contains("its outcome is unknown"), "{text}");
        assert!(!text.contains("Tool execution cancelled."), "{text}");
        let fields = structured.as_ref().expect("structured content");
        assert_eq!(fields["code"], "exec_stop_unconfirmed", "{fields}");
        assert_eq!(fields["env"], "worker-a", "{fields}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn foreground_interrupt_confirmed_stop_keeps_cancelled_result() {
        let (failed, text, _) = foreground_cancel_case("fg-cancel-healthy", false).await;
        assert!(failed, "{text}");
        assert!(text.contains("Command cancelled."), "{text}");
        assert!(!text.contains("its outcome is unknown"), "{text}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn foreground_wait_error_reports_cleanup_stop_outcome() {
        for (command, expected_code) in [
            ("fg-wait-error-disconnect", "env_offline"),
            ("fg-wait-error-refused", "exec_wait_failed"),
            ("fg-wait-error-healthy", "exec_wait_failed"),
        ] {
            let home = Home::new();
            let (model, _) = CapturingScriptedModel::new(vec![
                vec![(
                    "exec",
                    json!({
                        "command": command,
                        "title": "Foreground wait error",
                        "env": "worker-a"
                    }),
                )],
                vec![],
            ]);
            let server = launch_server(&home, model, false).await;
            let _remote =
                mount_absent(&server, "worker-a", &home.worker_a().to_string_lossy()).await;
            let mut client = Client::connect(&server).await;
            let sid = create_session(&mut client, &home, &["local", "worker-a"]).await;
            attach(&mut client, &sid).await;
            submit(&mut client, &sid, "wait error").await;
            idle(&mut client, &sid).await;
            let (failed, text, structured) = last_tool_result(&server, &sid).await;
            server.shutdown();
            server.join().await.unwrap();
            assert!(failed, "{command}: {text}");
            let fields = structured.as_ref().expect("structured content");
            assert_eq!(fields["code"], expected_code, "{command}: {fields}");
            assert_eq!(fields["env"], "worker-a", "{command}: {fields}");
            assert!(text.contains("exec wait failed:"), "{command}: {text}");
            match command {
                "fg-wait-error-disconnect" => assert_disconnect_text(&text, "worker-a", false),
                "fg-wait-error-refused" => {
                    assert!(
                        text.contains(
                            "The command in environment `worker-a` was not confirmed to stop."
                        ),
                        "{text}"
                    );
                    assert!(text.contains("its outcome is unknown"), "{text}");
                }
                "fg-wait-error-healthy" => {
                    assert!(!text.contains("its outcome is unknown"), "{text}");
                }
                _ => unreachable!(),
            }
        }
    }

    async fn shell_disconnect_before_registration_case(immediate: bool, on_demand: bool) {
        let home = Home::new();
        let command = if immediate {
            "sleep 30"
        } else {
            "mkfifo shell-gate && read value <shell-gate"
        };
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "execute",
                json!({
                    "command": command,
                    "title": "Shell background disconnect before adopt",
                    "runInBackground": immediate,
                    "timeoutMs": 10,
                    "env": "worker-a"
                }),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, true).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": ["local", {"target": "worker-a", "cwd": home.worker_a(), "onDemand": on_demand}],
                    "defaultEnv": "local",
                    "toolMode": "shell",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        let sid = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned();
        attach(&mut client, &sid).await;
        let remote_home = home.worker_a().parent().unwrap().to_path_buf();
        let shell_output_dir = remote_home.join(".dim/exec").join(&sid).join("main");
        let mut hold = hold_start(&shell_output_dir);
        submit(&mut client, &sid, "shell disconnect before registration").await;
        tokio::time::timeout(WAIT_TIMEOUT, hold.arrived())
            .await
            .expect("the shell adopt pause was reached");
        tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
            .await
            .expect("remote dispose timed out")
            .expect("dispose failed");
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
        wait_offline(&mut client, "worker-a").await;
        drop(hold);
        idle(&mut client, &sid).await;
        let (failed, text, structured) = last_tool_result(&server, &sid).await;
        let events = chain_events(&live_session(&server, &sid), "main", ..)
            .await
            .unwrap();
        server.shutdown();
        server.join().await.unwrap();
        assert!(failed, "{text}");
        assert_disconnect_text(&text, "worker-a", on_demand);
        let fields = structured.as_ref().expect("structured content");
        assert_eq!(fields["code"], "env_offline", "{fields}");
        assert_eq!(fields["env"], "worker-a", "{fields}");
        assert!(
            !events
                .iter()
                .any(|event| matches!(&event.kind, EventKind::ExecStarted(_))),
            "a command that disconnected before registration must not emit exec/started"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_shell_background_disconnect_before_registration_reports_unknown_outcome() {
        shell_disconnect_before_registration_case(true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_shell_overflow_disconnect_before_registration_reports_unknown_outcome() {
        shell_disconnect_before_registration_case(false, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_demand_shell_background_disconnect_before_registration_keeps_on_demand_wording() {
        shell_disconnect_before_registration_case(true, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnected_remote_output_requests_distinguish_offline_unknown_and_deleted_file() {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({
                    "command": "bg-live-output",
                    "title": "Live output disconnect",
                    "runInBackground": true,
                    "env": "remote-live"
                }),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let live_root = format!("/nonexistent-live-output-{}", uuid::Uuid::new_v4());
        let remote = mount_absent(&server, "remote-live", &live_root).await;
        let mut client = Client::connect(&server).await;
        let sid = create_session(&mut client, &home, &["local", "remote-live"]).await;
        attach(&mut client, &sid).await;
        submit(&mut client, &sid, "start live remote task").await;
        idle(&mut client, &sid).await;
        let live_task_id = started_task(&server, &sid, "bg-live-output").await;
        tokio::time::timeout(WAIT_TIMEOUT, remote.view.dispose())
            .await
            .expect("dispose timed out")
            .expect("dispose failed");
        wait_offline(&mut client, "remote-live").await;

        let live_output = client
            .rpc(
                "session.exec.output",
                json!({"sessionId": sid, "branchId": "main", "taskId": live_task_id}),
            )
            .await;
        assert_eq!(
            live_output["error"]["data"]["appError"], "env_offline",
            "{live_output}"
        );
        assert!(
            live_output["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("remote-live"),
            "{live_output}"
        );

        let live_page = client
            .rpc(
                "session.exec.output.page",
                json!({"sessionId": sid, "branchId": "main", "taskId": live_task_id, "cursor": 0, "limit": 4096}),
            )
            .await;
        assert_eq!(
            live_page["error"]["data"]["appError"], "env_offline",
            "{live_page}"
        );
        assert!(
            live_page["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("remote-live"),
            "{live_page}"
        );

        let unknown_output = client
            .rpc(
                "session.exec.output",
                json!({"sessionId": sid, "branchId": "main", "taskId": "no-such-task"}),
            )
            .await;
        assert_eq!(
            unknown_output["error"]["data"]["appError"], "exec_task_unknown",
            "{unknown_output}"
        );
        let unknown_page = client
            .rpc(
                "session.exec.output.page",
                json!({"sessionId": sid, "branchId": "main", "taskId": "no-such-task", "cursor": 0, "limit": 4096}),
            )
            .await;
        assert_eq!(
            unknown_page["error"]["data"]["appError"], "exec_task_unknown",
            "{unknown_page}"
        );
        remote.disconnect.send_replace(true);
        wait_exec_ended(&mut client, &live_task_id).await;
        idle(&mut client, &sid).await;

        let (model_done, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({
                    "command": "printf 'line-one\\nline-two\\n'",
                    "title": "Finished remote output",
                    "runInBackground": true,
                    "env": "worker-a"
                }),
            )],
            vec![],
        ]);
        server.shutdown();
        server.join().await.unwrap();

        let server = launch_server(&home, model_done, false).await;
        let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let sid = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &sid).await;
        submit(&mut client, &sid, "finish remote background command").await;
        idle(&mut client, &sid).await;
        let done_task_id = started_task(&server, &sid, "printf 'line-one\\nline-two\\n'").await;
        let events = chain_events(&live_session(&server, &sid), "main", ..)
            .await
            .unwrap();
        if !events
            .iter()
            .any(|event| matches!(&event.kind, EventKind::ExecEnded(data) if data.task_id == done_task_id))
        {
            wait_exec_ended(&mut client, &done_task_id).await;
        }
        idle(&mut client, &sid).await;
        let output_path = chain_events(&live_session(&server, &sid), "main", ..)
            .await
            .unwrap()
            .into_iter()
            .find_map(|event| match &event.kind {
                EventKind::ExecStarted(data) if data.task_id == done_task_id => {
                    Some(data.output_path.clone())
                }
                _ => None,
            })
            .expect("finished task output path");

        let online_page = client
            .rpc(
                "session.exec.output.page",
                json!({"sessionId": sid, "branchId": "main", "taskId": done_task_id, "cursor": 0, "limit": 4096}),
            )
            .await;
        assert!(online_page.get("error").is_none(), "{online_page}");
        assert_eq!(online_page["result"]["text"], "line-one\nline-two\n");

        tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose())
            .await
            .expect("dispose timed out")
            .expect("dispose failed");
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
        wait_offline(&mut client, "worker-a").await;

        let offline_page = client
            .rpc(
                "session.exec.output.page",
                json!({"sessionId": sid, "branchId": "main", "taskId": done_task_id, "cursor": 0, "limit": 4096}),
            )
            .await;
        assert_eq!(
            offline_page["error"]["data"]["appError"], "env_offline",
            "{offline_page}"
        );
        assert!(
            offline_page["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("worker-a"),
            "{offline_page}"
        );

        let (view_b, task_b) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        std::fs::remove_file(&output_path).expect("delete remote output file");
        let deleted_page = client
            .rpc(
                "session.exec.output.page",
                json!({"sessionId": sid, "branchId": "main", "taskId": done_task_id, "cursor": 0, "limit": 4096}),
            )
            .await;
        assert_eq!(
            deleted_page["error"]["data"]["appError"], "exec_output_unavailable",
            "{deleted_page}"
        );

        let _ = tokio::time::timeout(WAIT_TIMEOUT, view_b.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task_b).await;
        server.shutdown();
        server.join().await.unwrap();
    }
}

mod decoupled_and_on_demand_wake {
    use super::*;
    use dim_agent_capabilities::environment::{EnvManifestPlugin, EnvService, EnvironmentManifest};
    use dim_agent_capabilities::file_storage::FileStoragePlugin;
    use dim_agent_capabilities::host_platform::{FileToolBoundary, HostPlatformPlugin, Os};
    use dim_app_server::environment::{
        ExecutionBackend, ExecutionProviderError, ExecutionProviderTargetStatus,
        ExecutionProvisionRequest, ExecutionProvisionedTarget, ExecutionWakeOutcome,
        ExecutionWakeRequest,
    };
    use rutis::Ctx;
    use rutis::host::BoxFuture;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::sync::Notify;

    async fn mount_files_only(
        server: &RunningServer,
        name: &str,
        root_dir: &Path,
    ) -> (FiberView, FiberView) {
        let target = MountTarget::remote(name).unwrap();
        let canonical = root_dir.canonicalize().unwrap();
        let files_plugin = FileStoragePlugin::for_target(vec![canonical.clone()], target.clone())
            .resolution_home(canonical.clone())
            .workspace_boundary(FileToolBoundary {
                workspace: canonical.clone(),
                home: canonical.clone(),
                write_roots: Vec::new(),
                read_only_roots: Vec::new(),
            });
        let files_view = server.root().plugin(files_plugin);
        wait_fiber_active(&files_view).await;
        let manifest_view = server.root().plugin(EnvManifestPlugin::new(
            target.clone(),
            EnvironmentManifest {
                target: target.as_str().to_owned(),
                os: Os::CURRENT,
                arch: std::env::consts::ARCH.to_owned(),
                home: canonical.to_string_lossy().into_owned(),
                roots: vec![canonical.to_string_lossy().into_owned()],
                services: vec![SERVICE_FILE_STORAGE.into()],
            },
        ));
        wait_fiber_active(&manifest_view).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        envs.wait_target(&target, &[SERVICE_FILE_STORAGE], WAIT_TIMEOUT)
            .await
            .expect("files-only target ready");
        (files_view, manifest_view)
    }

    async fn mount_platform_only(server: &RunningServer, name: &str, home_dir: &Path) -> FiberView {
        let target = MountTarget::remote(name).unwrap();
        let canonical = home_dir.canonicalize().unwrap();
        let view = server.root().plugin(HostPlatformPlugin::standalone(
            target.clone(),
            Some(canonical),
        ));
        wait_fiber_active(&view).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        envs.wait_target(&target, &[SERVICE_HOST_PLATFORM], WAIT_TIMEOUT)
            .await
            .expect("hostPlatform ready");
        view
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn newly_attached_session_receives_queued_availability_changes_in_order() {
        use dim_app_server::environment::{
            EnvironmentAvailabilityChanged, session::AvailabilityHold,
        };

        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model, false).await;
        let hold = Arc::new(AvailabilityHold::default());
        server.root().provide_as(hold.clone()).unwrap();
        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({"envs": [{"target": "worker-a", "cwd": home.worker_a()}]}),
            )
            .await;
        let session_id = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"));
        tokio::time::timeout(WAIT_TIMEOUT, hold.entered.notified())
            .await
            .expect("availability forwarder did not start");
        let attached = client
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");
        let snapshot = client
            .rpc("session.env.get", json!({"sessionId": session_id}))
            .await;
        assert_eq!(snapshot["result"]["envs"][0]["target"], "worker-a");
        assert_eq!(snapshot["result"]["envs"][0]["online"], false);

        let (observed, mut events) = tokio::sync::mpsc::unbounded_channel();
        let observer = server
            .root()
            .on::<EnvironmentAvailabilityChanged>(
                move |event: Arc<EnvironmentAvailabilityChanged>, _| {
                    if event.target.as_str() == "worker-a" {
                        let _ = observed.send(event.online);
                    }
                    async { Ok(None) }
                },
            )
            .unwrap();
        let (files, manifest) = mount_files_only(&server, "worker-a", &home.worker_a()).await;
        tokio::time::timeout(WAIT_TIMEOUT, async {
            assert_eq!(events.recv().await, Some(true));
            manifest.dispose().await.unwrap();
            assert_eq!(events.recv().await, Some(false));
        })
        .await
        .expect("registry did not publish both availability changes");
        hold.release.notify_one();
        for online in [true, false] {
            let notice = client
                .next_notice(|msg| {
                    msg["method"] == "session.notice"
                        && msg["params"]["source"] == "SessionEnvironments"
                        && msg["params"]["kind"] == "environments"
                })
                .await;
            assert_eq!(notice["params"]["sessionId"], session_id);
            let env = &notice["params"]["data"]["envs"][0];
            assert_eq!(env["target"], "worker-a");
            assert_eq!(env["online"], online);
        }

        observer.dispose().await.unwrap();
        files.dispose().await.unwrap();
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn detach_cannot_be_overtaken_by_an_older_availability_notice() {
        use dim_app_server::environment::session::AvailabilityHold;

        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model, false).await;
        let hold = Arc::new(AvailabilityHold {
            after_read: Some((MountTarget::remote("worker-a").unwrap(), WAIT_TIMEOUT)),
            ..Default::default()
        });
        server.root().provide_as(hold.clone()).unwrap();
        let mut owner = Client::connect(&server).await;
        let created = owner
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": ["local", {"target": "worker-a", "cwd": home.worker_a()}],
                    "defaultEnv": "local"
                }),
            )
            .await;
        let session_id = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"));
        let mut observer = Client::connect(&server).await;
        let (files, manifest) = mount_files_only(&server, "worker-a", &home.worker_a()).await;
        tokio::time::timeout(WAIT_TIMEOUT, hold.entered.notified())
            .await
            .expect("availability forwarder did not read the snapshot");
        let attached = observer
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");

        let detached = owner
            .rpc(
                "session.env.detach",
                json!({"sessionId": session_id, "target": "worker-a"}),
            )
            .await;
        hold.release.notify_one();
        assert!(detached.get("error").is_none(), "{detached}");

        let environments = |msg: &Value| {
            msg["method"] == "session.notice"
                && msg["params"]["sessionId"] == session_id
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
        };
        let first = observer.next_notice(environments).await;
        let last = observer.next_notice(environments).await;
        let first = &first["params"]["data"];
        let last = &last["params"]["data"];
        assert!(
            first["version"].as_u64().unwrap() <= last["version"].as_u64().unwrap(),
            "environment version regressed from {first} to {last}"
        );
        assert!(
            first["envs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|env| env["target"] == "worker-a" && env["online"] == true),
            "{first}"
        );
        assert_eq!(last["version"], detached["result"]["version"]);
        assert_eq!(last["envs"].as_array().unwrap().len(), 1);
        assert_eq!(last["envs"][0]["target"], "local");

        manifest.dispose().await.unwrap();
        files.dispose().await.unwrap();
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn files_only_target_admits_file_tools_and_rejects_unmarked_exec() {
        let home = Home::new();
        std::fs::write(home.worker_a().join("notes.txt"), "hello alpha\n").unwrap();
        let (model, requests) = CapturingScriptedModel::new(vec![
            vec![("read", json!({"path": "notes.txt"}))],
            vec![(
                "write",
                json!({"path": "created.txt", "content": "line one\nline two\n"}),
            )],
            vec![(
                "edit",
                json!({"path": "created.txt", "oldText": "line two", "newText": "line beta"}),
            )],
            vec![("glob", json!({"pattern": "*.txt"}))],
            vec![("grep", json!({"pattern": "beta"}))],
            vec![(
                "exec",
                json!({"command": "touch should-not-run.txt", "title": "Check exec"}),
            )],
            vec![("read", json!({"path": "created.txt"}))],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let (files_view, manifest_view) =
            mount_files_only(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;

        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": [
                        {"target": "local", "cwd": home.local_dir()},
                        {"target": "worker-a", "cwd": home.worker_a()}
                    ],
                    "defaultEnv": "worker-a",
                    "permissionPolicy": {"preset": "workspace-write"}
                }),
            )
            .await;
        let session_id = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned();

        let env_state = client
            .rpc("session.env.get", json!({"sessionId": session_id}))
            .await;
        let worker_view = env_state["result"]["envs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["target"] == "worker-a")
            .expect("worker-a in session.env.get");
        assert_eq!(worker_view["online"], true, "{env_state}");
        assert_eq!(
            worker_view["services"],
            json!(["fileStorage"]),
            "{env_state}"
        );

        run_turn(&mut client, &session_id, "exercise file tools and exec").await;

        assert!(
            !client
                .notices
                .iter()
                .any(|msg| msg["method"] == "approval.request"),
            "file tools in workspace-write and rejected exec must not ask approval: {:?}",
            client.notices
        );

        let request = requests.lock().unwrap()[0].clone();
        assert_prompt(
            &request,
            r#"<environment id=\"worker-a\" status=\"partial\""#,
        );
        assert_prompt(&request, "<services>fileStorage</services>");
        assert_prompt(&request, "<files>online</files>");
        assert_prompt(&request, "<execution>offline</execution>");

        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        assert_eq!(results.len(), 7, "{results:?}");
        assert!(!results[0].1, "read must succeed: {:?}", results[0]);
        assert!(results[0].2.contains("hello alpha"), "{:?}", results[0]);
        assert!(!results[1].1, "write must succeed: {:?}", results[1]);
        assert!(!results[2].1, "edit must succeed: {:?}", results[2]);
        assert!(!results[3].1, "glob must succeed: {:?}", results[3]);
        assert!(results[3].2.contains("created.txt"), "{:?}", results[3]);
        assert!(!results[4].1, "grep must succeed: {:?}", results[4]);
        assert!(results[4].2.contains("line beta"), "{:?}", results[4]);

        assert!(results[5].1, "exec must fail cleanly: {:?}", results[5]);
        assert_eq!(
            results[5].3.as_ref().and_then(|s| s.get("code")),
            Some(&json!("env_offline")),
            "{:?}",
            results[5]
        );
        assert_eq!(
            results[5].3.as_ref().and_then(|s| s.get("service")),
            Some(&json!("hostPlatform")),
            "{:?}",
            results[5]
        );
        assert!(
            !home.local_dir().join("should-not-run.txt").exists(),
            "rejected exec must never fall back to local"
        );
        assert!(
            !home.worker_a().join("should-not-run.txt").exists(),
            "rejected exec must not run on worker-a"
        );

        assert!(
            !results[6].1,
            "file tools must continue working after rejected exec: {:?}",
            results[6]
        );
        assert!(results[6].2.contains("line beta"), "{:?}", results[6]);

        let _ = tokio::time::timeout(WAIT_TIMEOUT, manifest_view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, files_view.dispose()).await;
        server.shutdown();
        server.join().await.unwrap();
    }

    struct LazyComputeBackend {
        provider_name: String,
        root: Ctx,
        target: MountTarget,
        home_dir: PathBuf,
        wake_calls: Arc<AtomicUsize>,
        mounted: Mutex<Option<FiberView>>,
    }

    impl LazyComputeBackend {
        async fn scale_down(&self) {
            let view = self.mounted.lock().unwrap().take();
            if let Some(view) = view {
                let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
            }
        }
    }

    impl ExecutionBackend for LazyComputeBackend {
        fn name(&self) -> &str {
            &self.provider_name
        }

        fn wake<'a>(
            &'a self,
            request: ExecutionWakeRequest,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ExecutionWakeOutcome, ExecutionProviderError>> {
            Box::pin(async move {
                if request.target != self.target || request.service != EnvService::HostPlatform {
                    return Ok(ExecutionWakeOutcome::NotHandled);
                }
                self.wake_calls.fetch_add(1, Ordering::SeqCst);
                if cancel.is_cancelled() {
                    return Err(ExecutionProviderError::Cancelled {
                        target: request.target,
                    });
                }
                let view = self.root.plugin(HostPlatformPlugin::standalone(
                    self.target.clone(),
                    Some(self.home_dir.clone()),
                ));
                wait_fiber_active(&view).await;
                let previous = self.mounted.lock().unwrap().replace(view);
                if let Some(previous) = previous {
                    let _ = tokio::time::timeout(WAIT_TIMEOUT, previous.dispose()).await;
                }
                Ok(ExecutionWakeOutcome::Ready)
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_demand_target_wakes_host_platform_pins_generation_and_runs_after_approval() {
        let home = Home::new();
        std::fs::write(home.worker_a().join("readme.txt"), "lazy-ready").unwrap();
        let (model, requests) = CapturingScriptedModel::new(vec![
            vec![("read", json!({"path": "readme.txt"}))],
            vec![],
        ]);
        let server = launch_server(&home, model.clone(), false).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        assert!(
            envs.has_provider("e2b"),
            "built-in E2B provider must be registered: {:?}",
            envs.provider_names()
        );
        let (files_view, manifest_view) =
            mount_files_only(&server, "worker-a", &home.worker_a()).await;

        let wake_calls = Arc::new(AtomicUsize::new(0));
        let backend = Arc::new(LazyComputeBackend {
            provider_name: "custom-compute".into(),
            root: server.root().clone(),
            target: MountTarget::remote("worker-a").unwrap(),
            home_dir: home.worker_a(),
            wake_calls: wake_calls.clone(),
            mounted: Mutex::new(None),
        });
        let duplicate_err = envs
            .register_provider_guard(Arc::new(LazyComputeBackend {
                provider_name: "e2b".into(),
                root: server.root().clone(),
                target: MountTarget::remote("worker-a").unwrap(),
                home_dir: home.worker_a(),
                wake_calls: Arc::new(AtomicUsize::new(0)),
                mounted: Mutex::new(None),
            }))
            .err()
            .expect("duplicate e2b provider must be rejected");
        assert!(matches!(
            duplicate_err,
            ExecutionProviderError::AlreadyRegistered { ref provider } if provider == "e2b"
        ));
        let _provider_guard = envs
            .register_provider_guard(backend.clone())
            .expect("register custom-compute backend");
        assert!(envs.provider_names().contains(&"custom-compute".to_owned()));

        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": [
                        {"target": "local", "cwd": home.local_dir()},
                        {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true}
                    ],
                    "defaultEnv": "worker-a",
                    "permissionPolicy": {"preset": "workspace-write"}
                }),
            )
            .await;
        let session_id = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned();
        let attached = client
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");

        run_turn(&mut client, &session_id, "read file without waking compute").await;
        assert_eq!(
            wake_calls.load(Ordering::SeqCst),
            0,
            "file-only read must not wake hostPlatform"
        );
        let first_prompt = requests.lock().unwrap()[0].clone();
        assert_prompt(
            &first_prompt,
            r#"<environment id=\"worker-a\" status=\"partial\""#,
        );
        assert_prompt(&first_prompt, "<files>online</files>");
        assert_prompt(&first_prompt, "<execution>not_started</execution>");

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "printf woken > woken-marker.txt && cat woken-marker.txt",
                    "title": "Run on lazy compute"
                }),
            )],
            vec![],
        ]);
        let submitted = client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "text": "run exec on lazy compute"
                }),
            )
            .await;
        assert!(submitted.get("error").is_none(), "{submitted}");

        let approval = client
            .next_notice(|msg| msg["method"] == "approval.request")
            .await;
        assert_eq!(
            wake_calls.load(Ordering::SeqCst),
            1,
            "exec must trigger wake before prompting for approval"
        );
        assert_eq!(approval["params"]["env"], "worker-a", "{approval}");
        let decided = client
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "requestId": approval["params"]["requestId"],
                    "decision": "allow"
                }),
            )
            .await;
        assert!(decided.get("error").is_none(), "{decided}");
        let idle_res = client
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await;
        assert!(idle_res.get("error").is_none(), "{idle_res}");

        assert_eq!(
            std::fs::read_to_string(home.worker_a().join("woken-marker.txt")).unwrap(),
            "woken"
        );
        assert!(!home.local_dir().join("woken-marker.txt").exists());

        backend.scale_down().await;
        let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        while envs.has_service_ready(
            &MountTarget::remote("worker-a").unwrap(),
            EnvService::HostPlatform,
        ) {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "printf replaced > replaced-marker.txt",
                    "title": "Generation check"
                }),
            )],
            vec![],
        ]);
        let submitted2 = client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "text": "test generation pinning"
                }),
            )
            .await;
        assert!(submitted2.get("error").is_none(), "{submitted2}");

        let approval2 = client
            .next_notice(|msg| msg["method"] == "approval.request")
            .await;
        assert_eq!(wake_calls.load(Ordering::SeqCst), 2);

        backend.scale_down().await;
        let replacement = mount_platform_only(&server, "worker-a", &home.worker_a()).await;

        let decided2 = client
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "requestId": approval2["params"]["requestId"],
                    "decision": "allow"
                }),
            )
            .await;
        assert!(decided2.get("error").is_none(), "{decided2}");
        let idle_res2 = client
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await;
        assert!(idle_res2.get("error").is_none(), "{idle_res2}");

        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let last = results.last().unwrap();
        assert!(last.1, "{last:?}");
        assert!(
            last.2.contains("was replaced while approval was pending"),
            "{last:?}"
        );
        assert!(!home.worker_a().join("replaced-marker.txt").exists());
        assert!(!home.local_dir().join("replaced-marker.txt").exists());

        let _ = tokio::time::timeout(WAIT_TIMEOUT, replacement.dispose()).await;
        backend.scale_down().await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, manifest_view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, files_view.dispose()).await;
        server.shutdown();
        server.join().await.unwrap();
    }

    struct GatedWakeBackend {
        name: String,
        target: MountTarget,
        root: Ctx,
        home_dir: PathBuf,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        observed_cancel: Arc<AtomicBool>,
        mount_after_gate: bool,
        mounted: Mutex<Option<FiberView>>,
    }

    impl GatedWakeBackend {
        async fn cleanup(&self) {
            let view = self.mounted.lock().unwrap().take();
            if let Some(view) = view {
                let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
            }
        }
    }

    impl ExecutionBackend for GatedWakeBackend {
        fn name(&self) -> &str {
            &self.name
        }

        fn wake<'a>(
            &'a self,
            request: ExecutionWakeRequest,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ExecutionWakeOutcome, ExecutionProviderError>> {
            Box::pin(async move {
                if request.target != self.target || request.service != EnvService::HostPlatform {
                    return Ok(ExecutionWakeOutcome::NotHandled);
                }
                self.entered.notify_waiters();
                let cancelled = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => true,
                    _ = self.release.notified() => false,
                };
                if cancelled {
                    self.observed_cancel.store(true, Ordering::SeqCst);
                    return Err(ExecutionProviderError::Cancelled {
                        target: request.target,
                    });
                }
                if self.mount_after_gate {
                    let view = self.root.plugin(HostPlatformPlugin::standalone(
                        self.target.clone(),
                        Some(self.home_dir.clone()),
                    ));
                    wait_fiber_active(&view).await;
                    let prev = self.mounted.lock().unwrap().replace(view);
                    if let Some(prev) = prev {
                        let _ = tokio::time::timeout(WAIT_TIMEOUT, prev.dispose()).await;
                    }
                }
                Ok(ExecutionWakeOutcome::Ready)
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_demand_wake_cancellation_timeout_and_detach_abort_without_execution_or_fallback() {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![vec![(
            "exec",
            json!({
                "command": "printf cancelled > cancelled-marker.txt",
                "title": "Cancelled wake"
            }),
        )]]);
        let server = launch_server(&home, model.clone(), false).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        let (files_view, manifest_view) =
            mount_files_only(&server, "worker-a", &home.worker_a()).await;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let observed_cancel = Arc::new(AtomicBool::new(false));
        let backend = Arc::new(GatedWakeBackend {
            name: "gated-wake".into(),
            target: MountTarget::remote("worker-a").unwrap(),
            root: server.root().clone(),
            home_dir: home.worker_a(),
            entered: entered.clone(),
            release: release.clone(),
            observed_cancel: observed_cancel.clone(),
            mount_after_gate: true,
            mounted: Mutex::new(None),
        });
        let _guard = envs.register_provider_guard(backend.clone()).unwrap();

        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": [
                        {"target": "local", "cwd": home.local_dir()},
                        {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true}
                    ],
                    "defaultEnv": "worker-a",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
        let attached = client
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");

        let entered_wait = entered.notified();
        tokio::pin!(entered_wait);
        entered_wait.as_mut().enable();
        let submitted = client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "text": "trigger cancel during wake"
                }),
            )
            .await;
        assert!(submitted.get("error").is_none(), "{submitted}");
        tokio::time::timeout(WAIT_TIMEOUT, entered_wait)
            .await
            .expect("wake entered");

        let stopped = client
            .rpc(
                "session.stop",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await;
        assert!(stopped.get("error").is_none(), "{stopped}");
        let idle_res = client
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await;
        assert!(idle_res.get("error").is_none(), "{idle_res}");
        assert!(
            observed_cancel.load(Ordering::SeqCst),
            "wake provider must observe cancellation"
        );

        let late_platform = mount_platform_only(&server, "worker-a", &home.worker_a()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!home.worker_a().join("cancelled-marker.txt").exists());
        assert!(!home.local_dir().join("cancelled-marker.txt").exists());
        let _ = tokio::time::timeout(WAIT_TIMEOUT, late_platform.dispose()).await;
        let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        while envs.has_service_ready(
            &MountTarget::remote("worker-a").unwrap(),
            EnvService::HostPlatform,
        ) {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        envs.set_wake_timeout(Duration::from_millis(150));
        observed_cancel.store(false, Ordering::SeqCst);
        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "printf timedout > timeout-marker.txt",
                    "title": "Timed out wake"
                }),
            )],
            vec![],
        ]);
        run_turn(&mut client, &session_id, "trigger timeout during wake").await;
        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let timeout_result = results.last().unwrap();
        assert!(timeout_result.1, "{timeout_result:?}");
        assert_eq!(
            timeout_result.3.as_ref().and_then(|s| s.get("code")),
            Some(&json!("env_wake_timeout")),
            "{timeout_result:?}"
        );
        assert_eq!(
            timeout_result.3.as_ref().and_then(|s| s.get("service")),
            Some(&json!("hostPlatform")),
            "{timeout_result:?}"
        );
        let late_platform_2 = mount_platform_only(&server, "worker-a", &home.worker_a()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!home.worker_a().join("timeout-marker.txt").exists());
        assert!(!home.local_dir().join("timeout-marker.txt").exists());
        let _ = tokio::time::timeout(WAIT_TIMEOUT, late_platform_2.dispose()).await;
        let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        while envs.has_service_ready(
            &MountTarget::remote("worker-a").unwrap(),
            EnvService::HostPlatform,
        ) {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        envs.set_wake_timeout(Duration::from_secs(10));
        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "printf detached > detached-marker.txt",
                    "title": "Detached while waking"
                }),
            )],
            vec![],
        ]);
        let entered_wait_2 = entered.notified();
        tokio::pin!(entered_wait_2);
        entered_wait_2.as_mut().enable();
        let submitted_detach = client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "text": "trigger detach during wake"
                }),
            )
            .await;
        assert!(
            submitted_detach.get("error").is_none(),
            "{submitted_detach}"
        );
        tokio::time::timeout(WAIT_TIMEOUT, entered_wait_2)
            .await
            .expect("wake entered for detach test");

        let detached = client
            .rpc(
                "session.env.detach",
                json!({"sessionId": session_id, "target": "worker-a"}),
            )
            .await;
        assert!(detached.get("error").is_none(), "{detached}");
        release.notify_waiters();

        let idle_detach = client
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await;
        assert!(idle_detach.get("error").is_none(), "{idle_detach}");
        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let detach_result = results.last().unwrap();
        assert!(detach_result.1, "{detach_result:?}");
        assert_eq!(
            detach_result.3.as_ref().and_then(|s| s.get("code")),
            Some(&json!("env_not_allowed")),
            "{detach_result:?}"
        );
        assert!(!home.worker_a().join("detached-marker.txt").exists());
        assert!(!home.local_dir().join("detached-marker.txt").exists());

        backend.cleanup().await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, manifest_view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, files_view.dispose()).await;
        server.shutdown();
        server.join().await.unwrap();
    }

    struct CustomSlot {
        files: FiberView,
        platform: FiberView,
        manifest: FiberView,
        remote_root: String,
        owner_session: Option<String>,
        claim_id: Option<u64>,
    }

    struct CustomProvisionBackend {
        root: Ctx,
        environments: Arc<ExecutionEnvironments>,
        base_dir: PathBuf,
        canonical_target: Option<MountTarget>,
        slots: Mutex<BTreeMap<MountTarget, CustomSlot>>,
    }

    impl CustomProvisionBackend {
        async fn dispose_slot(&self, target: &MountTarget, slot: CustomSlot) {
            let _ = tokio::time::timeout(WAIT_TIMEOUT, slot.manifest.dispose()).await;
            let _ = tokio::time::timeout(WAIT_TIMEOUT, slot.platform.dispose()).await;
            let _ = tokio::time::timeout(WAIT_TIMEOUT, slot.files.dispose()).await;
            let _ = self.environments.wait_removed(target, WAIT_TIMEOUT).await;
        }
    }

    impl ExecutionBackend for CustomProvisionBackend {
        fn name(&self) -> &str {
            "custom-sandbox"
        }

        fn provision<'a>(
            &'a self,
            request: ExecutionProvisionRequest,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ExecutionProvisionedTarget, ExecutionProviderError>> {
            Box::pin(async move {
                let target = match (&self.canonical_target, request.target) {
                    (Some(canonical), _) => canonical.clone(),
                    (None, Some(target)) => target,
                    (None, None) => {
                        MountTarget::remote(self.default_target_name()).map_err(|error| {
                            ExecutionProviderError::InvalidArgument(error.to_string())
                        })?
                    }
                };
                if self.slots.lock().unwrap().contains_key(&target) {
                    return Err(ExecutionProviderError::AlreadyConnected { target });
                }
                let dir = self.base_dir.join(target.as_str());
                std::fs::create_dir_all(&dir).unwrap();
                let canonical = dir.canonicalize().unwrap();
                let remote_root = request
                    .remote_root
                    .unwrap_or_else(|| canonical.to_string_lossy().into_owned());
                let files = self.root.plugin(
                    FileStoragePlugin::for_target(vec![canonical.clone()], target.clone())
                        .resolution_home(canonical.clone())
                        .workspace_boundary(FileToolBoundary {
                            workspace: canonical.clone(),
                            home: canonical.clone(),
                            write_roots: Vec::new(),
                            read_only_roots: Vec::new(),
                        }),
                );
                wait_fiber_active(&files).await;
                let platform = self.root.plugin(HostPlatformPlugin::standalone(
                    target.clone(),
                    Some(canonical.clone()),
                ));
                wait_fiber_active(&platform).await;
                let manifest = self.root.plugin(EnvManifestPlugin::new(
                    target.clone(),
                    EnvironmentManifest {
                        target: target.as_str().to_owned(),
                        os: Os::CURRENT,
                        arch: std::env::consts::ARCH.to_owned(),
                        home: canonical.to_string_lossy().into_owned(),
                        roots: vec![canonical.to_string_lossy().into_owned()],
                        services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
                    },
                ));
                wait_fiber_active(&manifest).await;
                let snapshot = self
                    .environments
                    .wait_target(
                        &target,
                        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
                        WAIT_TIMEOUT,
                    )
                    .await
                    .map_err(|error| ExecutionProviderError::ProviderFailed {
                        code: "custom_sandbox_failed",
                        message: error.to_string(),
                    })?;
                self.slots.lock().unwrap().insert(
                    target.clone(),
                    CustomSlot {
                        files,
                        platform,
                        manifest,
                        remote_root: remote_root.clone(),
                        owner_session: request.owner_session,
                        claim_id: request.claim_id,
                    },
                );
                Ok(ExecutionProvisionedTarget {
                    target,
                    remote_root,
                    environment: snapshot,
                })
            })
        }

        fn status(&self) -> BoxFuture<'_, Vec<ExecutionProviderTargetStatus>> {
            Box::pin(async move {
                self.slots
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(target, slot)| ExecutionProviderTargetStatus {
                        provider: self.name().to_owned(),
                        target: target.clone(),
                        remote_root: Some(slot.remote_root.clone()),
                        owner_session: slot.owner_session.clone(),
                    })
                    .collect()
            })
        }

        fn manages(&self, target: &MountTarget) -> bool {
            self.slots.lock().unwrap().contains_key(target)
        }

        fn teardown<'a>(
            &'a self,
            target: &'a MountTarget,
        ) -> BoxFuture<'a, Result<bool, ExecutionProviderError>> {
            Box::pin(async move {
                let removed = self.slots.lock().unwrap().remove(target);
                if let Some(slot) = removed {
                    self.dispose_slot(target, slot).await;
                    return Ok(true);
                }
                Ok(false)
            })
        }

        fn teardown_if_owned_by<'a>(
            &'a self,
            target: &'a MountTarget,
            session_id: &'a str,
        ) -> BoxFuture<'a, Result<bool, ExecutionProviderError>> {
            Box::pin(async move {
                let removed = {
                    let mut slots = self.slots.lock().unwrap();
                    let owned = slots
                        .get(target)
                        .is_some_and(|slot| slot.owner_session.as_deref() == Some(session_id));
                    owned.then(|| slots.remove(target)).flatten()
                };
                if let Some(slot) = removed {
                    self.dispose_slot(target, slot).await;
                    return Ok(true);
                }
                Ok(false)
            })
        }

        fn teardown_owned_by<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                let owned: Vec<(MountTarget, CustomSlot)> = {
                    let mut slots = self.slots.lock().unwrap();
                    let targets: Vec<MountTarget> = slots
                        .iter()
                        .filter(|(_, slot)| slot.owner_session.as_deref() == Some(session_id))
                        .map(|(target, _)| target.clone())
                        .collect();
                    targets
                        .into_iter()
                        .filter_map(|target| slots.remove(&target).map(|slot| (target, slot)))
                        .collect()
                };
                for (target, slot) in owned {
                    self.dispose_slot(&target, slot).await;
                }
            })
        }

        fn claims_intact(&self, claim_id: u64, targets: &[MountTarget]) -> bool {
            let slots = self.slots.lock().unwrap();
            targets.iter().all(|target| {
                slots
                    .get(target)
                    .is_some_and(|slot| slot.claim_id == Some(claim_id))
            })
        }

        fn commit_claim_owner(
            &self,
            claim_id: u64,
            targets: &[MountTarget],
            session_id: &str,
        ) -> bool {
            let mut slots = self.slots.lock().unwrap();
            let all_match = targets.iter().all(|target| {
                slots
                    .get(target)
                    .is_some_and(|slot| slot.claim_id == Some(claim_id))
            });
            if !all_match {
                return false;
            }
            for target in targets {
                if let Some(slot) = slots.get_mut(target) {
                    slot.claim_id = None;
                    slot.owner_session = Some(session_id.to_owned());
                }
            }
            true
        }

        fn rollback_claim<'a>(
            &'a self,
            claim_id: u64,
            target: &'a MountTarget,
        ) -> BoxFuture<'a, Result<(), ExecutionProviderError>> {
            Box::pin(async move {
                let removed = {
                    let mut slots = self.slots.lock().unwrap();
                    let owned = slots
                        .get(target)
                        .is_some_and(|slot| slot.claim_id == Some(claim_id));
                    owned.then(|| slots.remove(target)).flatten()
                };
                if let Some(slot) = removed {
                    self.dispose_slot(target, slot).await;
                }
                Ok(())
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn custom_execution_backend_provisions_tracks_status_and_tears_down_via_pluggable_seam() {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({
                    "command": "printf custom-ok > custom-marker.txt",
                    "title": "Run in custom backend"
                }),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        let backend = Arc::new(CustomProvisionBackend {
            root: server.root().clone(),
            environments: envs.clone(),
            base_dir: home.0.join("custom-sandboxes"),
            canonical_target: None,
            slots: Mutex::new(BTreeMap::new()),
        });
        let guard = envs
            .register_provider_guard(backend.clone())
            .expect("register custom-sandbox provider");
        assert!(envs.has_provider("e2b"));
        assert!(envs.has_provider("custom-sandbox"));

        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": [
                        {"target": "local", "cwd": home.local_dir()},
                        {"target": "custom-1", "provision": "custom-sandbox"}
                    ],
                    "defaultEnv": "custom-1",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        assert!(created.get("error").is_none(), "{created}");
        let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();

        let statuses = envs.provider_statuses().await;
        assert_eq!(statuses.len(), 1, "{statuses:?}");
        assert_eq!(statuses[0].provider, "custom-sandbox");
        assert_eq!(statuses[0].target.as_str(), "custom-1");
        assert_eq!(
            statuses[0].owner_session.as_deref(),
            Some(session_id.as_str())
        );

        run_turn(&mut client, &session_id, "run on custom provisioned target").await;
        assert_eq!(
            std::fs::read_to_string(
                home.0
                    .join("custom-sandboxes")
                    .join("custom-1")
                    .join("custom-marker.txt")
            )
            .unwrap(),
            "custom-ok"
        );

        let detached = client
            .rpc(
                "session.env.detach",
                json!({"sessionId": session_id, "target": "custom-1"}),
            )
            .await;
        assert!(detached.get("error").is_none(), "{detached}");
        assert!(
            envs.provider_statuses().await.is_empty(),
            "detach must tear down session-owned custom sandbox"
        );

        let attached_custom = client
            .rpc(
                "session.env.attach",
                json!({
                    "sessionId": session_id,
                    "provision": "custom-sandbox",
                    "makeDefault": true
                }),
            )
            .await;
        assert!(attached_custom.get("error").is_none(), "{attached_custom}");
        let statuses_after_attach = envs.provider_statuses().await;
        assert_eq!(statuses_after_attach.len(), 1, "{statuses_after_attach:?}");
        assert!(
            statuses_after_attach[0]
                .target
                .as_str()
                .starts_with("custom-sandbox-"),
            "{statuses_after_attach:?}"
        );

        let closed = client
            .rpc("session.close", json!({"sessionId": session_id}))
            .await;
        assert!(closed.get("error").is_none(), "{closed}");
        assert!(
            envs.provider_statuses().await.is_empty(),
            "closing session must tear down session-owned custom sandbox"
        );

        let direct_target = MountTarget::remote("custom-direct").unwrap();
        let direct = envs
            .provision_target(
                "custom-sandbox",
                ExecutionProvisionRequest {
                    target: Some(direct_target.clone()),
                    remote_root: None,
                    owner_session: None,
                    claim_id: None,
                },
                &CancellationToken::new(),
            )
            .await
            .expect("provision standalone custom target");
        assert_eq!(direct.target, direct_target);
        assert_eq!(envs.provider_statuses().await.len(), 1);
        assert!(
            envs.teardown_target(&direct_target)
                .await
                .expect("teardown managed target")
        );
        assert!(envs.provider_statuses().await.is_empty());
        assert!(
            !envs
                .teardown_target(&MountTarget::remote("unmanaged-box").unwrap())
                .await
                .expect("teardown unmanaged target returns false")
        );

        guard.unregister();
        assert!(!envs.has_provider("custom-sandbox"));
        server.shutdown();
        server.join().await.unwrap();
    }

    struct FailingWakeBackend {
        target: MountTarget,
    }

    impl ExecutionBackend for FailingWakeBackend {
        fn name(&self) -> &str {
            "failing-wake"
        }

        fn wake<'a>(
            &'a self,
            request: ExecutionWakeRequest,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ExecutionWakeOutcome, ExecutionProviderError>> {
            Box::pin(async move {
                if request.target != self.target || request.service != EnvService::HostPlatform {
                    return Ok(ExecutionWakeOutcome::NotHandled);
                }
                Err(ExecutionProviderError::ProviderFailed {
                    code: "compute_quota_exceeded",
                    message: "compute quota exhausted".into(),
                })
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn files_only_attachment_staging_concurrent_wake_coalescing_and_wake_failure() {
        let home = Home::new();
        let (model, requests) = CapturingScriptedModel::new(vec![vec![]]);
        let server = launch_server(&home, model.clone(), false).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        let (files_view, manifest_view) =
            mount_files_only(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;

        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": [
                        {"target": "local", "cwd": home.local_dir()},
                        {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true}
                    ],
                    "defaultEnv": "worker-a",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();

        let paste_content = "staged-on-files-only\n";
        let put_paste = client
            .rpc(
                "attachment.put",
                json!({"sessionId": session_id, "text": paste_content}),
            )
            .await;
        assert!(put_paste.get("error").is_none(), "{put_paste}");
        let paste_id = put_paste["result"]["attachmentId"]
            .as_str()
            .unwrap()
            .to_owned();
        let paste_local_path = put_paste["result"]["path"].as_str().unwrap().to_owned();

        let submitted = client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "user": {
                        "content": [
                            {"type": "text", "text": "stage without hostPlatform"},
                            {
                                "type": "attachment",
                                "fileId": paste_id,
                                "name": "paste.txt",
                                "bytes": paste_content.len(),
                                "text": format!("[Pasted text: {paste_local_path} (1 line)]")
                            }
                        ]
                    }
                }),
            )
            .await;
        assert!(submitted.get("error").is_none(), "{submitted}");
        let idle = client
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await;
        assert!(idle.get("error").is_none(), "{idle}");
        let request_json = prompt_json(&requests.lock().unwrap()[0]);
        assert!(
            request_json.contains(".dim/session-files/") && request_json.contains("env: worker-a"),
            "files-only target must stage session attachments without hostPlatform: {request_json}"
        );

        let fail_guard = envs
            .register_provider_guard(Arc::new(FailingWakeBackend {
                target: MountTarget::remote("worker-a").unwrap(),
            }))
            .unwrap();
        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "printf fail > fail-marker.txt",
                    "title": "Failing wake"
                }),
            )],
            vec![],
        ]);
        run_turn(&mut client, &session_id, "wake failure test").await;
        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let failed_wake = results.last().unwrap();
        assert!(failed_wake.1, "{failed_wake:?}");
        assert_eq!(
            failed_wake.3.as_ref().and_then(|s| s.get("code")),
            Some(&json!("env_wake_failed")),
            "{failed_wake:?}"
        );
        assert!(
            failed_wake.2.contains("compute quota exhausted"),
            "{failed_wake:?}"
        );
        assert!(!home.local_dir().join("fail-marker.txt").exists());
        fail_guard.unregister();

        let wake_calls = Arc::new(AtomicUsize::new(0));
        let observed_cancel = CancellationToken::new();
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let coalesce_backend = Arc::new(CoalescingWakeBackend {
            target: MountTarget::remote("worker-a").unwrap(),
            root: server.root().clone(),
            home_dir: home.worker_a(),
            wake_calls: wake_calls.clone(),
            observed_cancel: observed_cancel.clone(),
            entered: entered.clone(),
            release: release.clone(),
            mounted: Mutex::new(None),
        });
        let coalesce_guard = envs
            .register_provider_guard(coalesce_backend.clone())
            .unwrap();
        envs.set_wake_timeout(Duration::from_millis(200));
        let short_req = dim_agent_capabilities::environment::EnvironmentWakeRequest {
            target: "worker-a".into(),
            service: EnvService::HostPlatform,
            timeout_ms: Some(150),
        };
        let long_req = dim_agent_capabilities::environment::EnvironmentWakeRequest {
            target: "worker-a".into(),
            service: EnvService::HostPlatform,
            timeout_ms: Some(10_000),
        };
        let entered_wait = entered.notified();
        tokio::pin!(entered_wait);
        entered_wait.as_mut().enable();
        let root_a = server.root().clone();
        let root_b = server.root().clone();
        let task_a = tokio::spawn(async move {
            dim_agent_capabilities::environment::wake_env_service(
                &root_a,
                &short_req,
                &CancellationToken::new(),
            )
            .await
        });
        tokio::time::timeout(WAIT_TIMEOUT, entered_wait)
            .await
            .expect("first wake entered");
        let task_b = tokio::spawn(async move {
            dim_agent_capabilities::environment::wake_env_service(
                &root_b,
                &long_req,
                &CancellationToken::new(),
            )
            .await
        });
        let res_a = task_a.await.unwrap();
        assert!(
            matches!(
                res_a,
                Err(
                    dim_agent_capabilities::environment::EnvironmentWakeError::Timeout {
                        ref target,
                        service: EnvService::HostPlatform,
                    }
                ) if target == "worker-a"
            ),
            "short-timeout caller must time out on its own budget: {res_a:?}"
        );
        assert!(
            !observed_cancel.is_cancelled(),
            "short-timeout caller must not cancel a coalesced wake while longer waiters remain"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        release.notify_waiters();
        let res_b = task_b.await.unwrap();
        assert_eq!(
            res_b.unwrap(),
            dim_agent_capabilities::environment::EnvironmentWakeReply::Ready,
            "longer coalesced waiter must survive past initial caller timeout and default wake timeout"
        );
        assert_eq!(
            wake_calls.load(Ordering::SeqCst),
            1,
            "concurrent wakes for the same (target, service) must coalesce"
        );
        envs.set_wake_timeout(Duration::from_secs(60));

        let worker_target = MountTarget::remote("worker-a").unwrap();
        coalesce_backend.cleanup().await;
        envs.wait_target(&worker_target, &[SERVICE_FILE_STORAGE], WAIT_TIMEOUT)
            .await
            .expect("worker-a returns to files-only after cleanup");
        while envs
            .available_services(&worker_target)
            .iter()
            .any(|service| service == SERVICE_HOST_PLATFORM)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let lone_entered = entered.notified();
        tokio::pin!(lone_entered);
        lone_entered.as_mut().enable();
        let lone_short_req = dim_agent_capabilities::environment::EnvironmentWakeRequest {
            target: "worker-a".into(),
            service: EnvService::HostPlatform,
            timeout_ms: Some(120),
        };
        let lone_root = server.root().clone();
        let lone_task = tokio::spawn(async move {
            dim_agent_capabilities::environment::wake_env_service(
                &lone_root,
                &lone_short_req,
                &CancellationToken::new(),
            )
            .await
        });
        tokio::time::timeout(WAIT_TIMEOUT, lone_entered)
            .await
            .expect("lone short wake entered");
        let lone_res = lone_task.await.unwrap();
        assert!(
            matches!(
                lone_res,
                Err(
                    dim_agent_capabilities::environment::EnvironmentWakeError::Timeout {
                        ref target,
                        service: EnvService::HostPlatform,
                    }
                ) if target == "worker-a"
            ),
            "lone short-timeout caller must time out: {lone_res:?}"
        );
        tokio::time::timeout(WAIT_TIMEOUT, observed_cancel.cancelled())
            .await
            .expect(
                "lone short-timeout caller must cancel the backend wake when no waiters remain",
            );

        coalesce_guard.unregister();
        coalesce_backend.cleanup().await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, manifest_view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, files_view.dispose()).await;
        server.shutdown();
        server.join().await.unwrap();
    }

    struct CoalescingWakeBackend {
        target: MountTarget,
        root: Ctx,
        home_dir: PathBuf,
        wake_calls: Arc<AtomicUsize>,
        observed_cancel: CancellationToken,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        mounted: Mutex<Option<FiberView>>,
    }

    impl CoalescingWakeBackend {
        async fn cleanup(&self) {
            let view = self.mounted.lock().unwrap().take();
            if let Some(view) = view {
                let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
            }
        }
    }

    impl ExecutionBackend for CoalescingWakeBackend {
        fn name(&self) -> &str {
            "coalesce-wake"
        }

        fn wake<'a>(
            &'a self,
            request: ExecutionWakeRequest,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ExecutionWakeOutcome, ExecutionProviderError>> {
            Box::pin(async move {
                if request.target != self.target || request.service != EnvService::HostPlatform {
                    return Ok(ExecutionWakeOutcome::NotHandled);
                }
                self.wake_calls.fetch_add(1, Ordering::SeqCst);
                self.entered.notify_waiters();
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        self.observed_cancel.cancel();
                        return Err(ExecutionProviderError::Cancelled {
                            target: request.target,
                        });
                    }
                    _ = tokio::time::sleep(request.timeout) => {
                        return Err(ExecutionProviderError::Timeout {
                            target: request.target,
                        });
                    }
                    _ = self.release.notified() => {}
                }
                let view = self.root.plugin(HostPlatformPlugin::standalone(
                    self.target.clone(),
                    Some(self.home_dir.clone()),
                ));
                wait_fiber_active(&view).await;
                let prev = self.mounted.lock().unwrap().replace(view);
                if let Some(prev) = prev {
                    let _ = tokio::time::timeout(WAIT_TIMEOUT, prev.dispose()).await;
                }
                Ok(ExecutionWakeOutcome::Ready)
            })
        }
    }

    struct CancelSlotProvisionBackend {
        provider_name: &'static str,
        allocated_slots: Arc<AtomicUsize>,
        entered: Arc<Notify>,
        finish_on_cancel: bool,
    }

    impl ExecutionBackend for CancelSlotProvisionBackend {
        fn name(&self) -> &str {
            self.provider_name
        }

        fn provision<'a>(
            &'a self,
            request: ExecutionProvisionRequest,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ExecutionProvisionedTarget, ExecutionProviderError>> {
            Box::pin(async move {
                let target = request
                    .target
                    .unwrap_or_else(|| MountTarget::remote("slot-box").unwrap());
                self.allocated_slots.fetch_add(1, Ordering::SeqCst);
                self.entered.notify_waiters();
                cancel.cancelled().await;
                tokio::task::yield_now().await;
                if self.finish_on_cancel {
                    return Ok(ExecutionProvisionedTarget {
                        target: target.clone(),
                        remote_root: "/srv/raced".into(),
                        environment: dim_app_server::environment::EnvironmentSnapshot {
                            target,
                            online: true,
                            services: vec![
                                SERVICE_FILE_STORAGE.into(),
                                SERVICE_HOST_PLATFORM.into(),
                            ],
                            manifest: None,
                        },
                    });
                }
                self.allocated_slots.fetch_sub(1, Ordering::SeqCst);
                Err(ExecutionProviderError::Cancelled { target })
            })
        }

        fn teardown<'a>(
            &'a self,
            _target: &'a MountTarget,
        ) -> BoxFuture<'a, Result<bool, ExecutionProviderError>> {
            Box::pin(async move {
                self.allocated_slots.fetch_sub(1, Ordering::SeqCst);
                Ok(true)
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn custom_execution_backend_provision_cancel_releases_unfinished_and_raced_allocations() {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model, false).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");

        let yield_slots = Arc::new(AtomicUsize::new(0));
        let yield_entered = Arc::new(Notify::new());
        let yield_guard = envs
            .register_provider_guard(Arc::new(CancelSlotProvisionBackend {
                provider_name: "yield-cancel",
                allocated_slots: yield_slots.clone(),
                entered: yield_entered.clone(),
                finish_on_cancel: false,
            }))
            .unwrap();
        let wait_yield = yield_entered.notified();
        tokio::pin!(wait_yield);
        wait_yield.as_mut().enable();
        let cancel_a = CancellationToken::new();
        let envs_a = envs.clone();
        let cancel_a_task = cancel_a.clone();
        let handle_a = tokio::spawn(async move {
            envs_a
                .provision_target(
                    "yield-cancel",
                    ExecutionProvisionRequest {
                        target: Some(MountTarget::remote("slot-a").unwrap()),
                        remote_root: None,
                        owner_session: None,
                        claim_id: Some(101),
                    },
                    &cancel_a_task,
                )
                .await
        });
        tokio::time::timeout(WAIT_TIMEOUT, wait_yield)
            .await
            .expect("yield-cancel entered");
        assert_eq!(yield_slots.load(Ordering::SeqCst), 1);
        cancel_a.cancel();
        let result_a = handle_a.await.unwrap();
        assert!(
            matches!(result_a, Err(ExecutionProviderError::Cancelled { .. })),
            "{result_a:?}"
        );
        assert_eq!(
            yield_slots.load(Ordering::SeqCst),
            0,
            "cancelled provision must allow bounded cleanup so yielded slot release finishes"
        );
        yield_guard.unregister();

        let race_slots = Arc::new(AtomicUsize::new(0));
        let race_entered = Arc::new(Notify::new());
        let race_guard = envs
            .register_provider_guard(Arc::new(CancelSlotProvisionBackend {
                provider_name: "race-cancel",
                allocated_slots: race_slots.clone(),
                entered: race_entered.clone(),
                finish_on_cancel: true,
            }))
            .unwrap();
        let wait_race = race_entered.notified();
        tokio::pin!(wait_race);
        wait_race.as_mut().enable();
        let cancel_b = CancellationToken::new();
        let envs_b = envs.clone();
        let cancel_b_task = cancel_b.clone();
        let handle_b = tokio::spawn(async move {
            envs_b
                .provision_target(
                    "race-cancel",
                    ExecutionProvisionRequest {
                        target: Some(MountTarget::remote("slot-b").unwrap()),
                        remote_root: None,
                        owner_session: None,
                        claim_id: Some(102),
                    },
                    &cancel_b_task,
                )
                .await
        });
        tokio::time::timeout(WAIT_TIMEOUT, wait_race)
            .await
            .expect("race-cancel entered");
        assert_eq!(race_slots.load(Ordering::SeqCst), 1);
        cancel_b.cancel();
        let result_b = handle_b.await.unwrap();
        assert!(
            matches!(result_b, Err(ExecutionProviderError::Cancelled { .. })),
            "{result_b:?}"
        );
        assert_eq!(
            race_slots.load(Ordering::SeqCst),
            0,
            "provision completing during cancel settle must be rolled back via teardown"
        );
        race_guard.unregister();

        server.shutdown();
        server.join().await.unwrap();
        assert_eq!(yield_slots.load(Ordering::SeqCst), 0);
        assert_eq!(race_slots.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn custom_backend_canonical_rename_updates_default_and_rolls_back_collision() {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({
                    "command": "printf renamed-ok > renamed-marker.txt",
                    "title": "Run on canonical target"
                }),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        let canonical_target = MountTarget::remote("assigned-1").unwrap();
        let backend = Arc::new(CustomProvisionBackend {
            root: server.root().clone(),
            environments: envs.clone(),
            base_dir: home.0.join("renaming-sandboxes"),
            canonical_target: Some(canonical_target.clone()),
            slots: Mutex::new(BTreeMap::new()),
        });
        let guard = envs
            .register_provider_guard(backend.clone())
            .expect("register renaming custom-sandbox provider");

        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": [
                        {"target": "custom-1", "provision": "custom-sandbox"}
                    ],
                    "defaultEnv": "custom-1",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        assert!(created.get("error").is_none(), "{created}");
        let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();

        let env_view = client
            .rpc("session.env.get", json!({"sessionId": session_id}))
            .await;
        assert!(env_view.get("error").is_none(), "{env_view}");
        assert_eq!(env_view["result"]["defaultEnv"], "assigned-1", "{env_view}");
        assert_eq!(
            env_view["result"]["envs"][0]["target"], "assigned-1",
            "{env_view}"
        );

        run_turn(&mut client, &session_id, "run on canonical assigned-1").await;
        assert_eq!(
            std::fs::read_to_string(
                home.0
                    .join("renaming-sandboxes")
                    .join("assigned-1")
                    .join("renamed-marker.txt")
            )
            .unwrap(),
            "renamed-ok"
        );

        let closed = client
            .rpc("session.close", json!({"sessionId": session_id}))
            .await;
        assert!(closed.get("error").is_none(), "{closed}");
        assert!(
            envs.provider_statuses().await.is_empty(),
            "closing session must tear down canonically renamed target"
        );

        let collided = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": [
                        {"target": "assigned-1", "cwd": home.worker_a()},
                        {"target": "custom-2", "provision": "custom-sandbox"}
                    ],
                    "defaultEnv": "custom-2",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        assert!(
            collided.get("error").is_some(),
            "colliding canonical target must return a structured RPC error: {collided}"
        );
        assert!(
            envs.provider_statuses().await.is_empty(),
            "colliding canonical target must roll back its allocation"
        );

        guard.unregister();
        server.shutdown();
        server.join().await.unwrap();
    }

    struct StalledRollbackProvisionBackend {
        allocated_slots: Arc<AtomicUsize>,
        provision_entered: Arc<Notify>,
        teardown_entered: Arc<Notify>,
        release_teardown: Arc<Notify>,
        teardown_done: Arc<Notify>,
        fail_teardown: bool,
    }

    impl ExecutionBackend for StalledRollbackProvisionBackend {
        fn name(&self) -> &str {
            "stalled-rollback"
        }

        fn provision<'a>(
            &'a self,
            request: ExecutionProvisionRequest,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ExecutionProvisionedTarget, ExecutionProviderError>> {
            Box::pin(async move {
                let target = request
                    .target
                    .unwrap_or_else(|| MountTarget::remote("stalled-box").unwrap());
                self.allocated_slots.fetch_add(1, Ordering::SeqCst);
                self.provision_entered.notify_waiters();
                cancel.cancelled().await;
                tokio::task::yield_now().await;
                Ok(ExecutionProvisionedTarget {
                    target: target.clone(),
                    remote_root: "/srv/stalled".into(),
                    environment: dim_app_server::environment::EnvironmentSnapshot {
                        target,
                        online: true,
                        services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
                        manifest: None,
                    },
                })
            })
        }

        fn teardown<'a>(
            &'a self,
            _target: &'a MountTarget,
        ) -> BoxFuture<'a, Result<bool, ExecutionProviderError>> {
            Box::pin(async move {
                self.teardown_entered.notify_waiters();
                self.release_teardown.notified().await;
                if self.fail_teardown {
                    self.teardown_done.notify_waiters();
                    return Err(ExecutionProviderError::ProviderFailed {
                        code: "delete_failed",
                        message: "sandbox delete failed".into(),
                    });
                }
                self.allocated_slots.fetch_sub(1, Ordering::SeqCst);
                self.teardown_done.notify_waiters();
                Ok(true)
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_shutdown_stays_bounded_on_stalled_provision_rollback_and_releases_slot() {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model, false).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");

        let allocated_slots = Arc::new(AtomicUsize::new(0));
        let provision_entered = Arc::new(Notify::new());
        let teardown_entered = Arc::new(Notify::new());
        let release_teardown = Arc::new(Notify::new());
        let teardown_done = Arc::new(Notify::new());
        let guard = envs
            .register_provider_guard(Arc::new(StalledRollbackProvisionBackend {
                allocated_slots: allocated_slots.clone(),
                provision_entered: provision_entered.clone(),
                teardown_entered: teardown_entered.clone(),
                release_teardown: release_teardown.clone(),
                teardown_done: teardown_done.clone(),
                fail_teardown: false,
            }))
            .unwrap();

        let wait_provision = provision_entered.notified();
        tokio::pin!(wait_provision);
        wait_provision.as_mut().enable();
        let wait_teardown = teardown_entered.notified();
        tokio::pin!(wait_teardown);
        wait_teardown.as_mut().enable();
        let wait_done = teardown_done.notified();
        tokio::pin!(wait_done);
        wait_done.as_mut().enable();

        let mut client = Client::connect(&server).await;
        let local_dir = home.local_dir();
        let create_task = tokio::spawn(async move {
            client
                .rpc(
                    "session.create",
                    json!({
                        "cwd": local_dir,
                        "envs": [
                            {"target": "stalled-1", "provision": "stalled-rollback"}
                        ],
                        "defaultEnv": "stalled-1",
                        "permissionPolicy": {"preset": "full-access"}
                    }),
                )
                .await
        });

        tokio::time::timeout(WAIT_TIMEOUT, wait_provision)
            .await
            .expect("provision entered");
        assert_eq!(allocated_slots.load(Ordering::SeqCst), 1);

        let shutdown_start = tokio::time::Instant::now();
        server.shutdown();
        tokio::time::timeout(WAIT_TIMEOUT, wait_teardown)
            .await
            .expect("raced allocation entered rollback teardown");
        let join_result = tokio::time::timeout(Duration::from_secs(4), server.join())
            .await
            .expect("server.join must stay bounded while rollback teardown is stalled");
        let join_err = join_result.expect_err(
            "server.join must surface unresolved rollbacks instead of reporting clean shutdown",
        );
        assert!(
            join_err.to_string().contains("stalled-rollback@stalled-1"),
            "shutdown error must name the unresolved rollback target: {join_err}"
        );
        assert!(
            shutdown_start.elapsed() < Duration::from_secs(4),
            "shutdown must not wait unboundedly for stalled rollback"
        );
        assert_eq!(
            allocated_slots.load(Ordering::SeqCst),
            1,
            "stalled teardown must still be blocked until released"
        );

        release_teardown.notify_one();
        tokio::time::timeout(WAIT_TIMEOUT, wait_done)
            .await
            .expect("owned background rollback must complete once unblocked");
        assert_eq!(
            allocated_slots.load(Ordering::SeqCst),
            0,
            "owned background rollback must eventually release the allocation"
        );

        guard.unregister();
        create_task.abort();

        let fast_home = Home::new();
        let (fast_model, _) = CapturingScriptedModel::new(vec![]);
        let fast_server = launch_server(&fast_home, fast_model, false).await;
        let fast_envs = fast_server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        let fast_slots = Arc::new(AtomicUsize::new(0));
        let fast_provision_entered = Arc::new(Notify::new());
        let fast_teardown_entered = Arc::new(Notify::new());
        let fast_release_teardown = Arc::new(Notify::new());
        let fast_teardown_done = Arc::new(Notify::new());
        let fast_guard = fast_envs
            .register_provider_guard(Arc::new(StalledRollbackProvisionBackend {
                allocated_slots: fast_slots.clone(),
                provision_entered: fast_provision_entered.clone(),
                teardown_entered: fast_teardown_entered.clone(),
                release_teardown: fast_release_teardown.clone(),
                teardown_done: fast_teardown_done.clone(),
                fail_teardown: false,
            }))
            .unwrap();
        let wait_fast_provision = fast_provision_entered.notified();
        tokio::pin!(wait_fast_provision);
        wait_fast_provision.as_mut().enable();
        let wait_fast_teardown = fast_teardown_entered.notified();
        tokio::pin!(wait_fast_teardown);
        wait_fast_teardown.as_mut().enable();

        let mut fast_client = Client::connect(&fast_server).await;
        let fast_local_dir = fast_home.local_dir();
        let fast_create_task = tokio::spawn(async move {
            fast_client
                .rpc(
                    "session.create",
                    json!({
                        "cwd": fast_local_dir,
                        "envs": [
                            {"target": "fast-1", "provision": "stalled-rollback"}
                        ],
                        "defaultEnv": "fast-1",
                        "permissionPolicy": {"preset": "full-access"}
                    }),
                )
                .await
        });
        tokio::time::timeout(WAIT_TIMEOUT, wait_fast_provision)
            .await
            .expect("fast provision entered");
        fast_server.shutdown();
        tokio::time::timeout(WAIT_TIMEOUT, wait_fast_teardown)
            .await
            .expect("fast teardown entered");
        fast_release_teardown.notify_one();
        tokio::time::timeout(WAIT_TIMEOUT, fast_server.join())
            .await
            .expect("fast shutdown completes promptly")
            .expect("fast rollback completing within settle window must report graceful shutdown");
        assert_eq!(fast_slots.load(Ordering::SeqCst), 0);
        assert!(fast_envs.unresolved_rollbacks().is_empty());
        fast_guard.unregister();
        fast_create_task.abort();

        let fail_home = Home::new();
        let (fail_model, _) = CapturingScriptedModel::new(vec![]);
        let fail_server = launch_server(&fail_home, fail_model, false).await;
        let fail_envs = fail_server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        let fail_slots = Arc::new(AtomicUsize::new(0));
        let fail_provision_entered = Arc::new(Notify::new());
        let fail_teardown_entered = Arc::new(Notify::new());
        let fail_release_teardown = Arc::new(Notify::new());
        let fail_teardown_done = Arc::new(Notify::new());
        let fail_guard = fail_envs
            .register_provider_guard(Arc::new(StalledRollbackProvisionBackend {
                allocated_slots: fail_slots.clone(),
                provision_entered: fail_provision_entered.clone(),
                teardown_entered: fail_teardown_entered.clone(),
                release_teardown: fail_release_teardown.clone(),
                teardown_done: fail_teardown_done.clone(),
                fail_teardown: true,
            }))
            .unwrap();
        let wait_fail_provision = fail_provision_entered.notified();
        tokio::pin!(wait_fail_provision);
        wait_fail_provision.as_mut().enable();
        let wait_fail_teardown = fail_teardown_entered.notified();
        tokio::pin!(wait_fail_teardown);
        wait_fail_teardown.as_mut().enable();

        let mut fail_client = Client::connect(&fail_server).await;
        let fail_local_dir = fail_home.local_dir();
        let fail_create_task = tokio::spawn(async move {
            fail_client
                .rpc(
                    "session.create",
                    json!({
                        "cwd": fail_local_dir,
                        "envs": [
                            {"target": "failed-1", "provision": "stalled-rollback"}
                        ],
                        "defaultEnv": "failed-1",
                        "permissionPolicy": {"preset": "full-access"}
                    }),
                )
                .await
        });
        tokio::time::timeout(WAIT_TIMEOUT, wait_fail_provision)
            .await
            .expect("fail provision entered");
        fail_server.shutdown();
        tokio::time::timeout(WAIT_TIMEOUT, wait_fail_teardown)
            .await
            .expect("fail teardown entered");
        fail_release_teardown.notify_one();
        let fail_join_err = tokio::time::timeout(WAIT_TIMEOUT, fail_server.join())
            .await
            .expect("failed rollback shutdown completes promptly")
            .expect_err("failed rollback must be surfaced at shutdown instead of graceful exit");
        assert!(
            fail_join_err
                .to_string()
                .contains("stalled-rollback@failed-1")
                && fail_join_err.to_string().contains("sandbox delete failed"),
            "failed rollback error must name target and failure reason: {fail_join_err}"
        );
        assert_eq!(fail_slots.load(Ordering::SeqCst), 1);
        assert_eq!(fail_envs.unresolved_rollbacks().len(), 1);
        fail_guard.unregister();
        fail_create_task.abort();
    }
}
