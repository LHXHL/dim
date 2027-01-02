#![cfg(unix)]

#[path = "../../../xtask/src/allocation.rs"]
mod allocation;

#[global_allocator]
static ALLOCATOR: allocation::MeasuredAllocator = allocation::MeasuredAllocator;

use dim_acp::{AcpGateway, Io, auth::Login};
use dim_client::{Client, ConnectionConfig, DaemonProfile, Server};
use rutis::host::{CtxHost, FiberView};
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, time::Duration};
use tokio::{
    io::{
        AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf,
    },
    net::{TcpListener, UnixListener},
    sync::{mpsc, oneshot},
    time::{Instant, timeout_at},
};

const FEATURES: &[&str] = &[
    "session.create",
    "session.attach",
    "session.attach.expectedCwd",
    "session.detach",
    "session.submit",
    "session.history",
    "session.history.latestTurn",
    "session.input_lookup",
    "session.input.acrossBranches",
    "session.submit.requireDefault",
    "session.stop",
    "session.stop.turnId",
    "session.stop.submissionId",
    dim_agent_types::APPROVAL_TURN_FEATURE,
    "provider.routes.list",
    "provider.routes.set",
    "provider.routes.disable",
    "account.providers",
];

const LIMIT: Duration = Duration::from_secs(60);

const PROVIDER_ID: &str = "[\"dim\",\"fixture\",\"browser\",\"agent\"]";
const TERMINAL_ID: &str = "[\"dim\",\"fixture\",\"device\",\"terminal\"]";

#[derive(Clone, Copy, PartialEq)]
enum ArchiveServer {
    Goals,
    ChildHistory,
    Current,
    Legacy,
    HoldDetach,
}

#[derive(Clone, Copy, PartialEq)]
enum Daemon {
    Answer,
    V2Auth,
    Login {
        browser: bool,
        begin: bool,
    },
    V2Close,
    CloseCommands,
    Archive(ArchiveServer),
    ToolRead,
    ResumeConfig,
    V2Parity {
        branch_forks: bool,
    },
    Questions,
    ToolLive,
    ToolLiveHoldDetach,
    V2Extensions,
    Subagents(bool),
    Script,
    Directories,
    SystemPrompt(&'static str),
    ChildHistory,
    ChildDirectories(bool),
    ChildGoal,
    ChildPending,
    GoalRuns(bool),
    PendingInputs,
    HoldFirstDetach,
    Missing(&'static str),
    HoldProviders,
    RecordAndReject,
    BeforeFirstPacket {
        archives: usize,
        reconnects: usize,
        instance: &'static str,
    },
    ReconnectStalled,
    DisconnectOnAttach,
    DisconnectDuringHistory,
}

struct Controls {
    native: mpsc::UnboundedReceiver<Value>,
    frames: mpsc::UnboundedSender<Value>,
    release: Option<oneshot::Sender<()>>,
    methods: mpsc::UnboundedReceiver<String>,
    deadline: Instant,
}

impl Controls {
    async fn next_method(&mut self) -> String {
        timeout_at(self.deadline, self.methods.recv())
            .await
            .expect("the App Server receives the request before the test deadline")
            .expect("the fixture stays connected")
    }
}

struct Harness {
    root: rutis::Ctx,
    mounted: Option<FiberView>,
    peer: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    finished: oneshot::Receiver<dim_client::Result<()>>,
    server: tokio::task::JoinHandle<()>,
    deadline: Instant,
    _home: tempfile::TempDir,
}

async fn start(daemon: Daemon) -> (Harness, Controls) {
    start_with(
        daemon,
        false,
        64 * 1024,
        "http://127.0.0.1:9/callback".into(),
    )
    .await
}

async fn greeted(
    daemon: Daemon,
    instance: &str,
    listener: &UnixListener,
    deadline: Instant,
) -> (
    BufReader<tokio::net::unix::OwnedReadHalf>,
    tokio::net::unix::OwnedWriteHalf,
) {
    let (stream, _) = listener.accept().await.unwrap();
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let hello = read_frame(&mut read, deadline).await.unwrap();
    if instance == "slow-hello" {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(26)).await;
        tokio::time::resume();
    }
    let mut features = FEATURES.to_vec();
    if matches!(daemon, Daemon::Script | Daemon::SystemPrompt(""))
        && instance != "without-static-history"
    {
        features.push("session.history.static");
    }
    let offered_tool_live = hello["params"]["features"].as_array().is_some_and(|list| {
        list.iter()
            .any(|item| item == dim_agent_types::TOOL_LIVE_FEATURE)
    });
    if instance != "missing-tool-live"
        && offered_tool_live
        && daemon != Daemon::Missing(dim_agent_types::TOOL_LIVE_FEATURE)
    {
        features.push(dim_agent_types::TOOL_LIVE_FEATURE);
    }
    if matches!(
        daemon,
        Daemon::V2Close
            | Daemon::Script
            | Daemon::ChildHistory
            | Daemon::ChildDirectories(_)
            | Daemon::ChildGoal
            | Daemon::ChildPending
            | Daemon::Login { .. }
            | Daemon::Directories
            | Daemon::SystemPrompt(_)
            | Daemon::GoalRuns(_)
            | Daemon::PendingInputs
            | Daemon::ResumeConfig
            | Daemon::V2Parity { .. }
            | Daemon::CloseCommands
            | Daemon::Archive(_)
            | Daemon::ToolRead
            | Daemon::Questions
            | Daemon::ToolLive
            | Daemon::ToolLiveHoldDetach
            | Daemon::V2Extensions
            | Daemon::Subagents(_)
            | Daemon::HoldFirstDetach
            | Daemon::V2Auth
            | Daemon::Answer
    ) {
        features.extend(["session.branches", "session.turn.get"]);
    }
    match daemon {
        Daemon::Missing(feature) => {
            features.extend(["session.branches", "session.turn.get"]);
            features.retain(|name| *name != feature);
        }
        Daemon::Script
        | Daemon::Directories
        | Daemon::SystemPrompt(_)
        | Daemon::ChildHistory
        | Daemon::ChildDirectories(_)
        | Daemon::ChildGoal
        | Daemon::ChildPending
        | Daemon::GoalRuns(_)
        | Daemon::PendingInputs
        | Daemon::HoldFirstDetach
        | Daemon::ResumeConfig
        | Daemon::V2Parity { .. }
        | Daemon::CloseCommands
        | Daemon::Archive(_)
        | Daemon::ToolRead
        | Daemon::Questions
        | Daemon::ToolLive
        | Daemon::ToolLiveHoldDetach
        | Daemon::V2Extensions
        | Daemon::Subagents(_) => {
            features.retain(|name| name.starts_with("session."));
            if matches!(
                daemon,
                Daemon::Script | Daemon::V2Parity { .. } | Daemon::V2Extensions
            ) {
                features.push(dim_agent_types::USAGE_SOURCE_FEATURE);
            }
            features.push("mcp.temporary.capabilities");
            features.extend([
                "session.methods",
                "session.turn.get.inputId",
                "session.delete",
            ]);
            if daemon == Daemon::ChildDirectories(true) {
                features.push("session.additionalDirectories");
            }
            if daemon == Daemon::Directories {
                if instance != "without-directories" {
                    features.push("session.additionalDirectories");
                }
                features.extend([
                    "session.fork",
                    "session.fork.appendSystemPrompt",
                    "session.host_config.get",
                    "session.host_config.update",
                ]);
            }
            if let Daemon::SystemPrompt(missing) = daemon {
                features.extend([
                    "session.host_config.get",
                    "session.host_config.update",
                    "session.fork.cwd",
                    "session.fork",
                    "session.fork.appendSystemPrompt",
                    "mcp.temporary.stdio",
                ]);
                features.retain(|name| *name != missing);
                if instance == "legacy" {
                    features.retain(|name| *name != "session.fork.appendSystemPrompt");
                }
            }
            if matches!(
                daemon,
                Daemon::ChildHistory
                    | Daemon::ChildDirectories(_)
                    | Daemon::ChildPending
                    | Daemon::ChildGoal
            ) {
                features.extend([
                    "session.catalog.sessionIds",
                    "session.catalog",
                    "session.history.static",
                    "session.host_config.get",
                    "session.host_config.update",
                ]);
            }
            if matches!(daemon, Daemon::Subagents(_)) {
                if instance != "legacy" {
                    features.push("session.collaboration.cancel.appendReportFor");
                    if daemon == Daemon::Subagents(true) {
                        features.push("session.collaboration.cancel.requestEventId");
                    }
                }
                features.extend([
                    "session.rename",
                    "session.model.preview",
                    "provider.models.query",
                    "session.model.update",
                ]);
            }
            if matches!(
                daemon,
                Daemon::ResumeConfig | Daemon::V2Parity { .. } | Daemon::V2Extensions
            ) {
                features.extend([
                    "session.permission.get",
                    "session.permission.update",
                    "session.model.preview",
                    "provider.models.query",
                    "session.model.update",
                ]);
            }
            if let Daemon::V2Parity { branch_forks } = daemon {
                if branch_forks {
                    features.push("session.fork.branch");
                }
                features.extend([
                    "session.fork",
                    "session.branch_set_default",
                    "session.summaries",
                    "session.model.get",
                    "session.model.update.requireExpiredRoute",
                    "mcp.temporary.stdio",
                    "account.providers",
                    "account.usage",
                ]);
            }
            if daemon == Daemon::ChildGoal {
                features.push("session.goal");
            }
            if let Daemon::GoalRuns(runs) = daemon {
                features.push("session.goal");
                if runs && instance != "legacy" {
                    features.extend(["session.goal.get.run", "session.goal.pause.run"]);
                }
            }
            if daemon == Daemon::V2Extensions {
                features.extend([
                    "settings.read",
                    "session.fork",
                    "session.goal",
                    "session.rename",
                    "account.providers",
                    "account.status",
                    "account.usage",
                ]);
            }
            if let Daemon::Archive(server) = daemon {
                features.extend([
                    "session.history.static",
                    "session.archive",
                    "session.unarchive",
                    "session.summaries",
                    "session.exec.stop",
                ]);
                if server == ArchiveServer::Goals {
                    features.extend([
                        "session.goal",
                        "session.goal.get.run",
                        "session.goal.pause.run",
                    ]);
                }
                if server == ArchiveServer::ChildHistory {
                    features.extend(["session.catalog.sessionIds", "session.catalog"]);
                }
                if server != ArchiveServer::Legacy && instance != "legacy" {
                    features.push("session.archive.liveLoops");
                    if server == ArchiveServer::Current {
                        features.push("session.collaboration.cancel.requestEventId");
                    }
                }
            }
            if daemon == Daemon::CloseCommands {
                features.extend([
                    "session.exec.stop",
                    "session.permission.get",
                    "session.permission.update",
                ]);
            }
        }
        Daemon::Login { .. } | Daemon::V2Auth => {
            if matches!(daemon, Daemon::Login { begin: true, .. }) {
                features.extend(["account.login.begin", "provider.refresh"]);
            }
            if daemon == Daemon::V2Auth {
                features.retain(|name| !name.starts_with("provider.routes."));
            }
            features.extend([
                "account.logout",
                "account.status",
                "account.login.browser.begin",
                "account.login.browser.complete",
                "account.login.status",
                "account.login.cancel",
            ]);
        }
        Daemon::V2Close => features.extend(["mcp.temporary.capabilities", "session.delete"]),
        _ => {}
    }
    send(
        &mut write,
        json!({"jsonrpc":"2.0","id":hello["id"],"result":{
            "instanceId":instance,"serverVersion":"fixture","protocolVersion":3,
            "daemonProfile":{"kind":"product"},"features":features}}),
    )
    .await;
    (read, write)
}

async fn wait_for_native_reader(write: &mut tokio::net::unix::OwnedWriteHalf) {
    let padding = [b' '; 16 * 1024];
    loop {
        match write.try_write(&padding) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("App Server disconnected before the first packet: {error}"),
        }
    }
    write
        .write_all(&padding)
        .await
        .expect("the RPC reader must keep draining the App Server socket");
}

async fn start_with(
    daemon: Daemon,
    v2: bool,
    buffer_size: usize,
    redirect_uri: String,
) -> (Harness, Controls) {
    start_at(daemon, v2, buffer_size, redirect_uri, None).await
}

fn bind_server(home: &tempfile::TempDir) -> std::sync::Arc<UnixListener> {
    let endpoint = home.path().join("daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::sync::Arc::new(listener)
}

fn gateway_line(line: std::io::Result<Option<String>>) -> Option<String> {
    match line {
        Ok(line) => line,
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => None,
        Err(error) => panic!("reading a gateway request: {error}"),
    }
}

#[tokio::test]
async fn fixture_accepts_a_gateway_close_with_an_unread_reply() {
    let (mut server, gateway) = tokio::net::UnixStream::pair().unwrap();
    server.write_all(b"{}\n").await.unwrap();
    drop(gateway);
    let mut lines = BufReader::new(server).lines();
    assert!(gateway_line(lines.next_line().await).is_none());
    assert!(gateway_line(Err(std::io::ErrorKind::ConnectionReset.into())).is_none());
}

async fn start_at(
    daemon: Daemon,
    v2: bool,
    buffer_size: usize,
    redirect_uri: String,
    listener: Option<std::sync::Arc<UnixListener>>,
) -> (Harness, Controls) {
    let deadline = Instant::now() + LIMIT;
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let listener = listener.unwrap_or_else(|| bind_server(&home));
    let endpoint = listener
        .local_addr()
        .unwrap()
        .as_pathname()
        .unwrap()
        .to_owned();
    let (release, released) = oneshot::channel();
    let (method_sink, methods) = mpsc::unbounded_channel();
    let (calls, native) = mpsc::unbounded_channel();
    let (frames, mut responses) = mpsc::unbounded_channel::<Value>();
    let server = tokio::spawn(async move {
        let (mut read, mut write) = greeted(daemon, "fixture", &listener, deadline).await;
        if matches!(
            daemon,
            Daemon::Script
                | Daemon::ChildHistory
                | Daemon::ChildDirectories(_)
                | Daemon::ChildGoal
                | Daemon::ChildPending
                | Daemon::Login { .. }
                | Daemon::Directories
                | Daemon::SystemPrompt(_)
                | Daemon::GoalRuns(_)
                | Daemon::PendingInputs
                | Daemon::HoldFirstDetach
                | Daemon::ResumeConfig
                | Daemon::V2Parity { .. }
                | Daemon::CloseCommands
                | Daemon::Archive(_)
                | Daemon::ToolRead
                | Daemon::Questions
                | Daemon::ToolLive
                | Daemon::ToolLiveHoldDetach
                | Daemon::V2Extensions
                | Daemon::Subagents(_)
        ) {
            let mut hold_detach = matches!(
                daemon,
                Daemon::HoldFirstDetach
                    | Daemon::ToolLiveHoldDetach
                    | Daemon::Archive(ArchiveServer::HoldDetach)
            );
            let mut lines = read.lines();
            let mut scoped = daemon == Daemon::GoalRuns(true);
            loop {
                tokio::select! {
                    line=lines.next_line()=>{
                        let Some(line)=gateway_line(line) else{return};
                        let frame:Value=serde_json::from_str(&line).unwrap();
                        if scoped && frame["method"]=="session.stop" {
                            assert!(frame["params"]["turnId"].is_string(), "{frame}");
                        }
                        if frame["method"]=="provider.models.query" && matches!(daemon, Daemon::ResumeConfig | Daemon::Subagents(_)) {
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"models":[]}})).await;
                        } else if frame["method"]=="session.permission.get" && daemon == Daemon::CloseCommands {
                            let preset = if frame["params"]["branchId"]=="child" {"full-access"} else {"read-only"};
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"version":1,"policy":{"preset":preset}}})).await;
                        } else if frame["method"]=="session.permission.get" && daemon == Daemon::V2Extensions {
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"version":1,"policy":{"preset":"read-only"}}})).await;
                        } else if frame["method"]=="session.question.pending" && daemon == Daemon::V2Extensions {
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"branchId":frame["params"]["branchId"],"through":frame["params"]["through"].as_u64().unwrap_or(0),"batches":[]}})).await;
                        } else if frame["method"]=="session.methods" && matches!(daemon,Daemon::ChildDirectories(_)) {
                            let set = json!({"name":"session.additional_directories.set","mutating":true});
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":[set]}})).await;
                        } else if frame["method"]=="session.methods" && daemon == Daemon::V2Extensions {
                            let methods = [
                                "session.context.usage",
                                "session.goal.get",
                                "session.goal.set",
                                "session.goal.pause",
                                "session.goal.resume",
                                "session.goal.clear",
                                "session.suggestion.request",
                                "session.question.pending",
                                "session.question.respond",
                                "session.context.compact",
                            ]
                            .map(|name| json!({"name":name,"mutating":name.ends_with("respond")||name.ends_with("compact")||matches!(name,"session.goal.set"|"session.goal.pause"|"session.goal.resume"|"session.goal.clear")}));
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":methods}})).await;
                        } else if frame["method"]=="session.methods" && matches!(daemon, Daemon::GoalRuns(_) | Daemon::ChildGoal | Daemon::Archive(ArchiveServer::Goals)) {
                            let mut methods = [
                                "session.goal.get", "session.goal.set", "session.goal.pause",
                                "session.goal.resume", "session.goal.clear",
                            ].into_iter().map(|name| {
                                json!({"name":name,"mutating":name!="session.goal.get"})
                            }).collect::<Vec<_>>();
                            if daemon == Daemon::Archive(ArchiveServer::Goals) {
                                methods.push(json!({"name":"session.goal.edit","mutating":true}));
                            }
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":methods}})).await;
                        } else if frame["method"]=="session.methods" && daemon == Daemon::PendingInputs {
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":[{"name":"session.input.pending","mutating":false}]}})).await;
                        } else if frame["method"]=="session.methods" && daemon == Daemon::ToolRead {
                            let methods = ["session.exec.pending", "session.tool.get"]
                                .map(|name|json!({"name":name,"mutating":false}));
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":methods}})).await;
                        } else if frame["method"]=="session.methods" && matches!(daemon, Daemon::Archive(_)) {
                            let methods = ["session.exec.pending","session.loop.list","session.loop.start","session.loop.stop","session.collaboration.pending","session.collaboration.cancel"]
                                .map(|name|json!({"name":name,"mutating":name.ends_with("stop")||name.ends_with("start")||name.ends_with("cancel")}));
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":methods}})).await;
                        } else if frame["method"]=="session.methods" && daemon == Daemon::CloseCommands {
                            let methods = ["session.exec.pending","session.goal.get","session.goal.pause","shell.list","shell.stop"]
                                .map(|name|json!({"name":name,"mutating":name.ends_with("pause")||name.ends_with("stop")}));
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":methods}})).await;
                        } else if frame["method"]=="session.methods" && daemon == Daemon::Questions {
                            let methods = ["session.question.pending", "session.question.respond"]
                                .map(|name|json!({"name":name,"mutating":name.ends_with("respond")}));
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":methods}})).await;
                        } else if frame["method"]=="session.methods" && matches!(daemon, Daemon::ToolLive | Daemon::ToolLiveHoldDetach) {
                            let methods = [
                                "session.question.pending",
                                "session.question.respond",
                                dim_agent_types::TOOL_LIVE_FEATURE,
                                "session.context.compact",
                            ]
                            .map(|name|json!({"name":name,"mutating":name.ends_with("respond")||name.ends_with("compact")}));
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":methods}})).await;
                        } else if frame["method"]=="session.methods" && matches!(daemon,Daemon::Subagents(_)|Daemon::ChildPending) {
                            let mut methods = vec![
                                json!({"name":"session.collaboration.pending","mutating":false}),
                            ];
                            if matches!(daemon, Daemon::Subagents(_)) {
                                methods.push(json!({
                                    "name":"session.collaboration.cancel","mutating":true
                                }));
                            }
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":methods}})).await;
                        } else if frame["method"]=="session.methods" {
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"methods":[{"name":"session.context.compact","mutating":true},{"name":"session.question.respond","mutating":true}]}})).await;
                        } else if frame["method"]=="session.detach" && !std::mem::take(&mut hold_detach) {
                            let _=method_sink.send("session.detach".into());
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{}})).await;
                        } else {calls.send(frame).unwrap();}
                    }
                    frame=responses.recv()=>{
                        let Some(frame)=frame else{return};
                        if frame.is_null() {
                            wait_for_native_reader(&mut write).await;
                            method_sink.send("read".into()).unwrap();
                        }else if frame == true {
                            method_sink.send("written".into()).unwrap();
                        }else if let Some(count)=frame.as_u64(){
                            drop((lines,write));
                            for _ in 1..count {
                                let (read,mut writer)=greeted(daemon,"fixture",&listener,deadline).await;
                                writer.shutdown().await.unwrap();
                                drop((read,writer));
                            }
                            (read,write)=greeted(daemon,"fixture",&listener,deadline).await;
                            lines=read.lines();
                            let _=method_sink.send("reconnected".into());
                        }else if let Some(instance)=frame.as_str(){
                            scoped = daemon == Daemon::GoalRuns(true) && instance != "legacy";
                            drop((lines,write));
                            (read,write)=greeted(daemon,instance,&listener,deadline).await;
                            lines=read.lines();
                            let _=method_sink.send("reconnected".into());
                        }else{send(&mut write,frame).await;}
                    }
                }
            }
        }
        if daemon == Daemon::ReconnectStalled {
            drop((read, write));
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let hello = read_frame(&mut stream, deadline).await.unwrap();
            assert_eq!(hello["method"], "hello");
            method_sink.send("reconnecting".into()).unwrap();
            assert!(read_frame(&mut stream, deadline).await.is_none());
            method_sink.send("closed".into()).unwrap();
            return;
        }
        if let Daemon::BeforeFirstPacket {
            archives,
            reconnects,
            instance,
        } = daemon
        {
            for index in 0..archives {
                send(
                    &mut write,
                    json!({"jsonrpc":"2.0","method":"session.archive.changed",
                    "params":{"sessionId":format!("archived-{index}")}}),
                )
                .await;
                if (index + 1) % 64 == 0 && index + 1 < archives {
                    wait_for_native_reader(&mut write).await;
                }
            }
            for _ in 0..reconnects {
                drop((read, write));
                (read, write) = greeted(daemon, instance, &listener, deadline).await;
            }
            wait_for_native_reader(&mut write).await;
            method_sink.send("consumed".to_owned()).unwrap();
        }
        let (frames, mut requests) = mpsc::unbounded_channel();
        let reader = tokio::spawn(async move {
            while let Some(frame) = read_frame(&mut read, deadline).await {
                if frames.send(frame).is_err() {
                    break;
                }
            }
        });
        let mut released = released;
        let mut open = daemon != Daemon::HoldProviders;
        let mut held = Vec::new();
        let mut signed_in = false;
        let mut logged_out = false;
        let mut binding = None;
        let mut closing = false;
        let mut requested = false;
        loop {
            tokio::select! {
                Ok(()) = &mut released, if !open => {
                    open = true;
                    for id in held.drain(..) {
                        send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":[]})).await;
                    }
                }
                frame = requests.recv() => {
                    let Some(frame) = frame else { break };
                    let method = frame["method"].as_str().unwrap_or_default();
                    if !open && method != "account.providers" && method != "account.status" {
                        method_sink.send(method.to_owned()).ok();
                        held.push(frame["id"].clone());
                        continue;
                    }
                    if daemon == Daemon::V2Close {
                        let result = match method {
                            "session.create" => json!({"sessionId":"session"}),
                            "session.branches" => json!({"branches":[]}),
                            "session.attach" => json!({"sequence":8,"model":{"providerId":"test","modelId":"model"}}),
                            "session.history" => json!({"events":[],"through":8,"nextAfter":8,"done":true}),
                            "session.turn.get" => json!({"branchId":"main","through":8,"turn":null,"output":null}),
                            "session.mcp_temporary.attach" => {
                                assert_eq!(frame["params"]["servers"]["fixture"]["url"],"http://127.0.0.1:1/mcp");
                                binding = Some(frame["params"]["bindingId"].clone());
                                json!({})
                            }
                            "session.mcp_temporary.renew" => json!({}),
                            "session.mcp_temporary.detach" => {
                                assert_eq!(binding.take(), Some(frame["params"]["bindingId"].clone()));
                                method_sink.send(method.into()).unwrap();
                                json!({})
                            }
                            "session.detach" | "session.delete" => {
                                assert!(binding.is_none());
                                closing = true;
                                method_sink.send(method.into()).unwrap();
                                json!({})
                            }
                            "session.list" if requested && binding.is_some() => json!([{"sessionId":"session","attachedClients":2}]),
                            "session.list" => json!([]),
                            other => panic!("unexpected native call {other}"),
                        };
                        if method == "session.list" && !requested {
                            assert!(binding.is_some());
                            requested = true;
                            send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":"main","event":{"id":"start","sequence":9,"create_at":1,"type":"turn","name":"start","data":{"turn_id":"turn"}}}})).await;
                            send(&mut write, json!({"jsonrpc":"2.0","method":"approval.request","params":{
                                "sessionId":"session","branchId":"main","requestId":"approval",
                                "source":{"kind":"tool","turn_id":"turn","request_id":"model","call_id":"command"},
                                "call":{"name":"exec","input":{"command":"echo test"}},"reason":"Run command?"}})).await;
                        } else if closing {
                            closing = false;
                            send(&mut write, json!({"jsonrpc":"2.0","method":"session.event","params":{
                                "sessionId":"session","branchId":"main","event":{
                                    "id":"end","sequence":10,"create_at":1,"type":"turn","name":"end",
                                    "data":{"turn_id":"turn","status":"cancelled","reason":"Session closed"}}}})).await;
                            if method == "session.delete" {
                                send(&mut write, json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}})).await;
                            }
                        }
                        send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"result":result})).await;
                        continue;
                    }
                    match method {
                        "account.login.browser.begin" if daemon == Daemon::V2Auth => {
                            assert_eq!(frame["params"]["providerId"],"fixture");
                            if logged_out {
                                send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32001,"message":"Login refused"}})).await;
                            } else {
                                send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{
                                    "attemptId":"attempt","authorizationUrl":"https://fixture.invalid/login",
                                    "expiresAt":4102444800000_u64}})).await;
                                method_sink.send(method.into()).unwrap();
                            }
                        }
                        "account.login.browser.complete" if daemon == Daemon::V2Auth => {
                            assert_eq!(frame["params"]["attemptId"],"attempt");
                            assert!(frame["params"]["callbackUrl"].as_str().unwrap().ends_with("/callback?code=fixture"));
                            signed_in = true;
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{}})).await;
                        }
                        "account.login.status" if daemon == Daemon::V2Auth => {
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{"status":"pending"}})).await;
                        }
                        "account.logout" if daemon == Daemon::V2Auth => {
                            assert!(signed_in);
                            logged_out = true;
                            assert_eq!(frame["params"], json!({"providerId":"fixture"}));
                            signed_in = false;
                            method_sink.send(method.into()).unwrap();
                            send(&mut write,json!({"jsonrpc":"2.0","id":frame["id"],"result":{}})).await;
                        }
                        "account.providers" => send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"result":[
                            {"providerId":"fixture","displayName":"Fixture","loginMethods":["browser","device"]}
                        ]})).await,
                        "account.status" => send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"result":{"account":signed_in.then(|| json!({}))}})).await,
                        "provider.routes.list" | "session.list" if daemon == Daemon::DisconnectOnAttach => {
                            method_sink.send(method.to_owned()).unwrap();
                        }
                        "provider.routes.list" => send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"result":[]})).await,
                        "provider.routes.disable" if matches!(daemon, Daemon::DisconnectOnAttach | Daemon::DisconnectDuringHistory) => {
                            send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"result":true})).await;
                        }
                        "session.attach" if daemon == Daemon::DisconnectOnAttach => break,
                        "session.attach" if daemon == Daemon::DisconnectDuringHistory => {
                            send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"result":{}})).await;
                        }
                        "session.turn.get" if daemon == Daemon::DisconnectDuringHistory => {
                            send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],
                                "result":{"branchId":frame["params"]["branchId"],"through":8,"turn":null,"output":null}})).await;
                        }
                        "session.history" if daemon == Daemon::DisconnectDuringHistory => {
                            if frame["params"]["before"].is_number() {
                                method_sink.send(method.to_owned()).unwrap();
                                released.await.unwrap();
                                break;
                            }
                            send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],
                                "result":{"events":[],"through":8,"nextAfter":8,"done":true}})).await;
                        }
                        method if daemon == Daemon::RecordAndReject => {
                            method_sink.send(method.to_owned()).ok();
                            send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32602,"message":"Invalid params"}})).await;
                        }
                        _ => {}
                    }
                }
            }
        }
        drop(write);
        reader.await.expect("the fixture reader ends cleanly");
    });
    let connection = ConnectionConfig {
        endpoint,
        server: Server {
            program: "unused".into(),
            embedded: false,
        },
        profile: Some(DaemonProfile::Product),
        client_kind: "other",
        client_name: "AcpGateway",
        protocol_version: 3,
    };
    let protocols = if v2 {
        dim_acp::Protocols::Auto
    } else {
        dim_acp::Protocols::default()
    };
    let client = Client::connect_with_features(&connection, dim_acp::NATIVE_FEATURES)
        .await
        .unwrap();
    let (peer, transport) = tokio::io::duplex(buffer_size);
    let (reader, writer) = tokio::io::split(transport);
    let (gateway, finished) = AcpGateway::new(
        client,
        Io {
            reader: Box::new(reader),
            writer: Box::new(writer),
        },
        None,
        env!("CARGO_PKG_VERSION").to_owned(),
    );
    let gateway = gateway.login(Login {
        directory: "https://fixture.invalid".into(),
        redirect_uri,
        open_browser: if matches!(daemon, Daemon::Login { browser: false, .. }) {
            None
        } else if matches!(daemon, Daemon::V2Auth | Daemon::Login { browser: true, .. }) {
            Some(|_| true)
        } else {
            Some(|_| false)
        },
        terminal_args: Some(vec!["dimcode".into()]),
    });
    let gateway = gateway.protocols(protocols);
    let root = rutis::Ctx::root().unwrap();
    let mounted = root.plugin(gateway);
    (&mounted).await.unwrap();
    let (reader, writer) = tokio::io::split(peer);
    (
        Harness {
            root,
            mounted: Some(mounted),
            peer: BufReader::new(reader),
            writer,
            finished,
            server,
            deadline,
            _home: home,
        },
        Controls {
            native,
            frames,
            release: Some(release),
            methods,
            deadline,
        },
    )
}

async fn read_frame(
    reader: &mut (impl AsyncBufReadExt + Unpin),
    deadline: Instant,
) -> Option<Value> {
    let mut line = String::new();
    let read = timeout_at(deadline, reader.read_line(&mut line))
        .await
        .expect("a frame or EOF before the test deadline")
        .unwrap();
    (read > 0).then(|| serde_json::from_str(&line).unwrap())
}

async fn send(writer: &mut (impl AsyncWriteExt + Unpin), value: Value) {
    writer
        .write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
    writer.flush().await.unwrap();
}

fn mark_history_end(id: &str) {
    drop(dim_acp::lookup_gate::install(format!(
        "history:{}:{id}",
        tokio::runtime::Handle::current().id()
    )));
}

fn history_complete(frame: &Value) -> bool {
    assert_ne!(
        frame["params"]["update"]["sessionUpdate"], "config_option_update",
        "{frame}"
    );
    frame["method"] == "_test/history_complete"
}

impl Harness {
    async fn history_complete(&mut self) {
        let frame = self.frame().await;
        assert!(history_complete(&frame), "{frame}");
    }

    async fn updates_before_history_end(&mut self) -> Vec<Value> {
        let mut updates = Vec::new();
        loop {
            let frame = self.frame().await;
            if history_complete(&frame) {
                return updates;
            }
            assert_eq!(frame["method"], "session/update", "{frame}");
            updates.push(frame["params"]["update"].clone());
        }
    }

    async fn frame(&mut self) -> Value {
        self.read_frame()
            .await
            .expect("the peer stays open until the test closes it")
    }

    async fn read_frame(&mut self) -> Option<Value> {
        read_frame(&mut self.peer, self.deadline).await
    }

    async fn read_until_close(&mut self) -> Vec<Value> {
        let mut frames = Vec::new();
        while let Some(frame) = self.read_frame().await {
            frames.push(frame);
        }
        frames
    }

    async fn reply(&mut self, id: u64) -> Value {
        loop {
            let frame = self.frame().await;
            if frame["id"] == json!(id) {
                return frame;
            }
        }
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) {
        send(
            &mut self.writer,
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .await;
    }

    async fn initialize(&mut self, id: u64, params: Value) -> Value {
        send(
            &mut self.writer,
            json!({"jsonrpc":"2.0","id":id,"method":"initialize","params":params}),
        )
        .await;
        self.reply(id).await
    }

    async fn shutdown(&mut self) {
        self.writer.shutdown().await.unwrap();
    }

    async fn dispose(&mut self) {
        if let Some(mounted) = self.mounted.take() {
            mounted.dispose().await.unwrap();
        }
    }

    async fn finish(mut self) {
        let _ = self.writer.shutdown().await;
        timeout_at(self.deadline, &mut self.finished)
            .await
            .expect("the gateway finishes before the test deadline")
            .expect("the gateway reports its result")
            .expect("the gateway ends cleanly");
        self.dispose().await;
        self.root.shutdown().await.unwrap();
        timeout_at(self.deadline, self.server)
            .await
            .expect("the fixture server ends before the test deadline")
            .unwrap();
    }
}

fn initialize_result(auth_methods: Value) -> Value {
    json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
            "mcpCapabilities": {"http": false, "sse": false},
            "sessionCapabilities": {"list": {}, "resume": {}, "close": {}},
            "auth": {},
            "providers": {},
            "_meta": {"lody": {
                "sessionHistory": {"version": 2},
                "compaction": {"version": 1},
                "tasks": {"version": 1, "background": true},
                "subagentEvents": {"version": 1}
            }}
        },
        "authMethods": auth_methods,
        "agentInfo": {"name": "dimcode", "version": env!("CARGO_PKG_VERSION")},
    })
}

fn agent_auth() -> Value {
    json!([{"id": PROVIDER_ID, "name": "Fixture (browser)"}])
}

fn terminal_auth() -> Value {
    json!([{
        "type": "terminal",
        "id": TERMINAL_ID,
        "name": "Fixture (device)",
        "args": ["dimcode", "--auth-setup", TERMINAL_ID],
    }])
}

#[tokio::test]
async fn initialize_replies_are_exact_for_each_first_packet() {
    let rows = [
        (
            "protocol 1",
            json!({"protocolVersion": 1, "clientCapabilities": {
                "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            agent_auth(),
        ),
        (
            "newer client with valid info",
            json!({"protocolVersion": 2, "info": {"name": "fixture-client", "version": "1.0"},
                "capabilities": {"_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            agent_auth(),
        ),
        (
            "newer client without info",
            json!({"protocolVersion": 2, "capabilities": {
                "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            agent_auth(),
        ),
        (
            "newer client with malformed info",
            json!({"protocolVersion": 2, "info": {"name": 7}, "capabilities": {
                "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            agent_auth(),
        ),
        (
            "newer client with a readable terminal capability beside an unreadable elicitation capability",
            json!({"protocolVersion": 2, "info": {"name": "fixture-client", "version": "1.0"},
                "capabilities": {"auth": {"terminal": {}}, "elicitation": "unreadable",
                    "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            terminal_auth(),
        ),
    ];
    for (index, (name, params, auth_methods)) in rows.into_iter().enumerate() {
        let (mut harness, _controls) = start(Daemon::Answer).await;
        let reply = harness.initialize(index as u64 + 1, params).await;
        assert_eq!(
            reply["result"],
            initialize_result(auth_methods),
            "{name}: {reply}"
        );
        harness.finish().await;
    }
}

#[tokio::test]
async fn a_batch_gets_one_error_frame_and_nothing_else() {
    let (mut harness, _controls) = start(Daemon::Answer).await;
    send(
        &mut harness.writer,
        json!([{"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":1,"clientCapabilities":{}}}]),
    )
    .await;
    send(
        &mut harness.writer,
        json!({"jsonrpc":"2.0","id":2,"method":"initialize",
            "params":{"protocolVersion":1,"clientCapabilities":{}}}),
    )
    .await;
    let batch = harness.frame().await;
    assert_eq!(batch.get("id"), Some(&Value::Null), "{batch}");
    assert_eq!(batch["error"]["code"], json!(-32600), "{batch}");
    let initialize = harness.frame().await;
    assert_eq!(initialize["id"], json!(2), "{initialize}");
    assert!(initialize.get("result").is_some(), "{initialize}");
    harness.shutdown().await;
    let rest = harness.read_until_close().await;
    assert!(rest.is_empty(), "{rest:?}");
    harness.finish().await;
}

#[tokio::test]
async fn every_request_gets_one_answer_when_the_request_limit_is_reached() {
    let (mut harness, mut controls) = start(Daemon::HoldProviders).await;
    harness
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    for id in 10..139 {
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":id,"method":"providers/list","params":{}}),
        )
        .await;
    }
    let mut replies = Vec::new();
    loop {
        let reply = harness.frame().await;
        let limit = reply["error"]["code"] == json!(-32001);
        replies.push(reply);
        if limit {
            break;
        }
    }
    assert_eq!(
        replies.last().unwrap()["error"]["message"],
        json!("ACP has 128 requests in flight"),
        "{replies:?}"
    );
    controls.release.take().unwrap().send(()).unwrap();
    while replies.len() < 129 {
        replies.push(harness.frame().await);
    }
    let mut ids: Vec<_> = replies
        .iter()
        .filter_map(|reply| reply["id"].as_u64())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, (10..139).collect::<Vec<_>>(), "{replies:?}");
    for reply in &replies {
        if reply.get("error").is_some() {
            assert_eq!(reply["error"]["code"], json!(-32001), "{reply}");
        } else {
            assert_eq!(reply["result"], json!({"providers": []}), "{reply}");
        }
    }
    harness.shutdown().await;
    let rest = harness.read_until_close().await;
    assert!(rest.is_empty(), "{rest:?}");
    harness.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_request_gets_the_queue_full_error_while_notifications_fill_the_inbox() {
    let (mut harness, _controls) = start(Daemon::Answer).await;
    harness
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    let mut batch = String::new();
    for _ in 0..256 {
        batch.push_str("{\"jsonrpc\":\"2.0\",\"method\":\"session/cancel\",\"params\":{}}\n");
    }
    batch.push_str("{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"providers/list\",\"params\":{}}\n");
    harness.writer.write_all(batch.as_bytes()).await.unwrap();
    harness.writer.flush().await.unwrap();
    let reply = harness.frame().await;
    assert_eq!(reply["id"], json!(99), "{reply}");
    assert_eq!(reply["error"]["code"], json!(-32001), "{reply}");
    assert_eq!(
        reply["error"]["message"],
        json!("ACP request queue is full"),
        "{reply}"
    );
    harness.shutdown().await;
    let rest = harness.read_until_close().await;
    assert!(rest.is_empty(), "{rest:?}");
    harness.finish().await;
}

async fn hold_three_requests() -> (Harness, Controls) {
    let (mut harness, mut controls) = start(Daemon::HoldProviders).await;
    harness
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    for id in 10..13 {
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":id,"method":"providers/list","params":{}}),
        )
        .await;
    }
    for _ in 0..3 {
        assert_eq!(controls.next_method().await, "provider.routes.list");
    }
    (harness, controls)
}

fn assert_closing_answer_once_per_request(replies: &[Value], expected: &[u64]) {
    let mut ids: Vec<_> = replies
        .iter()
        .filter_map(|reply| reply["id"].as_u64())
        .collect();
    assert_eq!(replies.len(), expected.len(), "{replies:?}");
    ids.sort_unstable();
    assert_eq!(ids, expected, "{replies:?}");
    for reply in replies {
        assert!(reply.get("result").is_none(), "{reply}");
        assert_eq!(reply["error"]["code"], json!(-32800), "{reply}");
        assert_eq!(
            reply["error"]["message"],
            json!("ACP connection is closing"),
            "{reply}"
        );
        assert_eq!(
            reply["error"]["data"],
            json!({"code": "connection_closing"}),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn closing_the_client_write_end_answers_each_held_request_once() {
    let (mut harness, _controls) = hold_three_requests().await;
    harness.shutdown().await;
    let replies = harness.read_until_close().await;
    assert_closing_answer_once_per_request(&replies, &[10, 11, 12]);
    harness.finish().await;
}

#[tokio::test]
async fn unloading_the_gateway_answers_each_held_request_once() {
    let (mut harness, _controls) = hold_three_requests().await;
    harness.dispose().await;
    let replies = harness.read_until_close().await;
    assert_closing_answer_once_per_request(&replies, &[10, 11, 12]);
    harness.finish().await;
}

#[tokio::test]
async fn shutdown_bounds_a_request_that_does_not_stop() {
    for stop_gateway in [false, true] {
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = reserved.local_addr().unwrap().port();
        drop(reserved);
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let (mut harness, mut controls) =
            start_with(Daemon::HoldProviders, false, 64 * 1024, redirect_uri).await;
        harness
            .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
            .await;
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":10,"method":"providers/list","params":{}}),
        )
        .await;
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":11,"method":"authenticate","params":{"methodId":PROVIDER_ID}}),
        )
        .await;
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":12,"method":"providers/list","params":{}}),
        )
        .await;
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(controls.next_method().await);
        }
        seen.sort_unstable();
        assert_eq!(
            seen,
            vec![
                "account.login.browser.begin",
                "provider.routes.list",
                "provider.routes.list",
            ]
        );
        let started = Instant::now();
        if stop_gateway {
            harness.dispose().await;
        } else {
            harness.shutdown().await;
        }
        let replies = harness.read_until_close().await;
        assert_closing_answer_once_per_request(&replies, &[10, 11, 12]);
        harness.finish().await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "shutdown took {:?} (stop_gateway={stop_gateway})",
            started.elapsed()
        );
    }
}

#[tokio::test]
async fn shutdown_bounds_a_client_that_does_not_read() {
    for stop_gateway in [false, true] {
        let (mut harness, mut controls) = start_with(
            Daemon::HoldProviders,
            false,
            1024,
            "http://127.0.0.1:9/callback".into(),
        )
        .await;
        harness
            .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
            .await;
        for id in 10..26 {
            send(
                &mut harness.writer,
                json!({"jsonrpc":"2.0","id":id,"method":"providers/list","params":{}}),
            )
            .await;
        }
        for _ in 0..16 {
            assert_eq!(controls.next_method().await, "provider.routes.list");
        }
        let started = Instant::now();
        if stop_gateway {
            harness.dispose().await;
        } else {
            harness.shutdown().await;
        }
        harness.finish().await;
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "shutdown took {:?} (stop_gateway={stop_gateway})",
            started.elapsed()
        );
    }
}

#[tokio::test]
async fn session_new_parses_only_stdio_servers_and_no_system_prompt() {
    let rows = [
        (
            "stdio without a type",
            json!({"cwd": "/tmp", "mcpServers": [
                {"name": "docs", "command": "/opt/bin/docs-mcp", "args": [], "env": []}]}),
            true,
        ),
        (
            "stdio with an explicit type",
            json!({"cwd": "/tmp", "mcpServers": [
                {"name": "docs", "type": "stdio", "command": "/opt/bin/docs-mcp", "args": [], "env": []}]}),
            true,
        ),
        (
            "stdio with a null type",
            json!({"cwd": "/tmp", "mcpServers": [
                {"name": "docs", "type": null, "command": "/opt/bin/docs-mcp", "args": [], "env": []}]}),
            false,
        ),
        (
            "stdio with an unknown type",
            json!({"cwd": "/tmp", "mcpServers": [
                {"name": "docs", "type": "bogus", "command": "/opt/bin/docs-mcp", "args": [], "env": []}]}),
            false,
        ),
        (
            "system prompt as a string",
            json!({"cwd": "/tmp", "mcpServers": [], "systemPrompt": "hello"}),
            false,
        ),
    ];
    for (name, params, reaches_app_server) in rows {
        let (mut harness, mut controls) = start(Daemon::RecordAndReject).await;
        harness
            .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
            .await;
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":params}),
        )
        .await;
        let reply = harness.reply(2).await;
        if reaches_app_server {
            assert_eq!(controls.next_method().await, "session.create", "{name}");
            assert!(reply.get("error").is_some(), "{name}: {reply}");
        } else {
            assert_eq!(reply["error"]["code"], json!(-32602), "{name}: {reply}");
            assert!(
                controls.methods.try_recv().is_err(),
                "{name}: the App Server received a request"
            );
        }
        harness.finish().await;
    }
}

fn first_packets() -> [(&'static str, Value); 4] {
    [
        (
            "protocol 1",
            json!({"protocolVersion": 1, "clientCapabilities": {
                "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
        ),
        (
            "a newer protocol",
            json!({"protocolVersion": 3, "info": {"name": "fixture-client", "version": "1.0"},
                "capabilities": {"_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
        ),
        (
            "protocol 2",
            json!({"protocolVersion": 2, "info": {"name": "fixture-client", "version": "1.0"},
                "capabilities": {"_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
        ),
        (
            "both protocols",
            json!({"protocolVersion": 2, "info": {"name": "fixture-client", "version": "1.0"},
                "capabilities": {"_meta": {"lody": {"sessionHistory": {"version": 2}}}},
                "clientInfo": {"name": "fixture-client", "version": "0.1"},
                "clientCapabilities": {
                    "auth": {"terminal": true},
                    "_meta": {"lody": {"elicitation": {"version": 1}}}}}),
        ),
    ]
}

async fn assert_providers_listed(harness: &mut Harness, name: &str) {
    send(
        &mut harness.writer,
        json!({"jsonrpc":"2.0","id":200,"method":"providers/list","params":{}}),
    )
    .await;
    let listed = harness.reply(200).await;
    assert_eq!(
        listed["result"],
        json!({"providers": []}),
        "{name}: {listed}"
    );
}

#[tokio::test]
async fn every_first_packet_keeps_the_version_one_reply_on_a_product_connection() {
    for (index, (name, params)) in first_packets().into_iter().enumerate() {
        let (mut harness, _controls) = start(Daemon::Answer).await;
        let reply = harness.initialize(index as u64 + 1, params).await;
        assert_eq!(
            reply["result"],
            initialize_result(agent_auth()),
            "{name}: {reply}"
        );
        assert_providers_listed(&mut harness, name).await;
        harness.finish().await;
    }
}

#[tokio::test]
async fn a_registered_version_two_side_takes_one_two_and_two_and_keeps_the_choice() {
    for (index, (name, params)) in first_packets().into_iter().enumerate() {
        let (mut harness, _controls) = start_with(
            Daemon::Answer,
            true,
            64 * 1024,
            "http://127.0.0.1:9/callback".into(),
        )
        .await;
        let id = index as u64 + 1;
        let reply = harness.initialize(id, params).await;
        if index == 0 {
            assert_eq!(
                reply["result"],
                initialize_result(agent_auth()),
                "{name}: {reply}"
            );
            assert_providers_listed(&mut harness, name).await;
            let repeated = harness
                .initialize(
                    50,
                    json!({"protocolVersion": 2, "info": {"name": "again", "version": "1.0"}}),
                )
                .await;
            assert_eq!(
                repeated["error"]["code"],
                json!(-32600),
                "{name}: {repeated}"
            );
            harness.finish().await;
            continue;
        }
        assert_eq!(
            reply["result"]["protocolVersion"],
            json!(2),
            "{name}: {reply}"
        );
        assert_eq!(
            reply["result"]["info"],
            json!({"name": "dimcode", "version": env!("CARGO_PKG_VERSION")}),
            "{name}: {reply}"
        );
        assert!(
            reply["result"].get("agentInfo").is_none(),
            "{name}: {reply}"
        );
        assert_eq!(
            reply["result"]["capabilities"],
            json!({"session":{"prompt":{"image":{},"embeddedContext":{}}},"providers":{}}),
            "{name}: {reply}"
        );
        assert!(
            reply["result"].get("authMethods").is_none(),
            "{name}: {reply}"
        );
        let again = json!({"protocolVersion":2,"info":{"name":"again","version":"1"}});
        assert_eq!(
            harness.initialize(49, again.clone()).await["result"],
            reply["result"]
        );
        assert_providers_listed(&mut harness, name).await;
        for method in [
            "session/load",
            "session/set_mode",
            "session/fork",
            "authenticate",
            "auth/login",
            "auth/logout",
            "session/delete",
            "session/archive",
            "session/unarchive",
            "session/options",
            "session/set_title",
            "tool_call/cancel",
            "terminal/cancel",
            "_lody/session/goal",
            "_lody/rate_limits/get",
            "_missing",
        ] {
            send(
                &mut harness.writer,
                json!({"jsonrpc":"2.0","id":201,"method":method,"params":{"sessionId":"missing"}}),
            )
            .await;
            assert_eq!(
                harness.reply(201).await["error"]["code"],
                -32601,
                "{method}"
            );
        }
        assert_eq!(harness.initialize(50, again).await["error"]["code"], -32600);
        let lowered = harness
            .initialize(51, json!({"protocolVersion": 1, "clientCapabilities": {}}))
            .await;
        assert_eq!(lowered["error"]["code"], json!(-32022), "{name}: {lowered}");
        assert_eq!(
            lowered["error"]["data"],
            json!({"requested": 1, "supported": [2]}),
            "{name}: {lowered}"
        );
        harness.finish().await;
    }
}

#[tokio::test]
async fn unloading_before_the_first_packet_does_not_wait_for_the_client() {
    let (mut harness, _controls) = start(Daemon::Answer).await;
    let started = Instant::now();
    harness.dispose().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "unloading took {elapsed:?}"
    );
    assert_eq!(harness.read_frame().await, None);
    harness.finish().await;
}

#[tokio::test]
async fn a_reconnect_before_the_first_packet_keeps_the_handshake_and_providers_usable() {
    assert_usable_after(0, 1, "fixture").await;
}

#[tokio::test]
async fn a_new_instance_before_the_first_packet_works_without_a_stderr_reader() {
    const CHILD: &str = "DIM_TEST_ACP_CLOSED_STDERR";
    const COMPLETED: &str = "DIM_TEST_ACP_CLOSED_STDERR_COMPLETED";
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    if std::env::var(CHILD).as_deref() == Ok(test) {
        std::panic::set_hook(Box::new(|info| println!("{info}")));
        assert_usable_after(0, 1, "replacement").await;
        println!("{COMPLETED}");
        return;
    }
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, test)
        .stderr(writer)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && stdout.contains(COMPLETED),
        "closed stderr child did not complete the test ({}): {stdout}",
        child.status
    );
}

#[tokio::test]
async fn archive_broadcasts_before_the_first_packet_do_not_exhaust_the_gateway() {
    assert_usable_after(320, 0, "fixture").await;
}

#[tokio::test(start_paused = true)]
async fn repeated_reconnects_before_the_first_packet_do_not_exhaust_the_gateway() {
    assert_usable_after(1, 128, "fixture").await;
}

async fn assert_usable_after(archives: usize, reconnects: usize, instance: &'static str) {
    let (mut harness, mut controls) = start(Daemon::BeforeFirstPacket {
        archives,
        reconnects,
        instance,
    })
    .await;
    assert_eq!(controls.next_method().await, "consumed");
    let reply = harness
        .initialize(
            1,
            json!({"protocolVersion": 1, "clientCapabilities": {
                "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
        )
        .await;
    assert_eq!(reply["result"], initialize_result(agent_auth()), "{reply}");
    assert_providers_listed(&mut harness, "after the reconnect").await;
    harness.shutdown().await;
    let rest = harness.read_until_close().await;
    assert!(rest.is_empty(), "{rest:?}");
    harness.finish().await;
}

#[tokio::test(start_paused = true)]
async fn reconnect_expiry_before_the_first_packet_ends_the_gateway() {
    let (mut harness, mut controls) = start(Daemon::ReconnectStalled).await;
    assert_eq!(controls.next_method().await, "reconnecting");
    tokio::time::advance(Duration::from_secs(31)).await;
    assert_eq!(controls.next_method().await, "closed");
    let _ = harness.writer.write_all(b"[]\n").await;
    assert_eq!(harness.read_frame().await, None);
    let error = (&mut harness.finished).await.unwrap().unwrap_err();
    assert!(error.to_string().contains("daemon_unavailable"), "{error}");
    harness.dispose().await;
    harness.root.shutdown().await.unwrap();
    harness.server.await.unwrap();
}

async fn disable_provider(daemon: Daemon, buffer_size: usize) -> (Harness, Controls) {
    let (mut harness, controls) = start_with(
        daemon,
        false,
        buffer_size,
        "http://127.0.0.1:9/callback".into(),
    )
    .await;
    let initialized = harness
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    assert_eq!(initialized["result"]["protocolVersion"], 1, "{initialized}");
    send(
        &mut harness.writer,
        json!({"jsonrpc":"2.0","id":2,"method":"providers/disable","params":{"providerId":"fixture"}}),
    )
    .await;
    let disabled = harness.reply(2).await;
    assert_eq!(disabled["result"], json!({}), "{disabled}");
    (harness, controls)
}

async fn load_until_failure_stalls(harness: &mut Harness, id: Value) {
    send(
        &mut harness.writer,
        json!({"jsonrpc":"2.0","id":id,"method":"session/load",
            "params":{"sessionId":"session","cwd":"/tmp","mcpServers":[]}}),
    )
    .await;
    let first = timeout_at(harness.deadline, harness.peer.fill_buf())
        .await
        .unwrap()
        .unwrap();
    assert!(!first.is_empty() && !first.contains(&b'\n'));
}

async fn blocked_failure_reply() -> Harness {
    let (mut harness, _) = disable_provider(Daemon::DisconnectOnAttach, 64).await;
    load_until_failure_stalls(&mut harness, json!(3)).await;
    assert_eq!(harness.peer.buffer().len(), 64);
    harness
}

async fn assert_connection_failed(mut harness: Harness) {
    let error = timeout_at(harness.deadline, &mut harness.finished)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("daemon_unavailable"), "{error}");
    harness.dispose().await;
    harness.root.shutdown().await.unwrap();
    harness.server.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn client_eof_preserves_the_failure_reply_and_drain_deadline() {
    let mut harness = blocked_failure_reply().await;
    harness.shutdown().await;
    assert!(
        tokio::time::timeout(Duration::from_secs(3), &mut harness.finished)
            .await
            .is_err(),
        "client EOF cut short the five-second failure drain"
    );
    let replies = harness.read_until_close().await;
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["id"], 3);
    assert_eq!(replies[0]["error"]["code"], -32001);
    assert_eq!(replies[0]["error"]["data"]["code"], "daemon_unavailable");
    assert_connection_failed(harness).await;
}

#[tokio::test(start_paused = true)]
async fn unloading_preserves_the_failure_when_output_is_blocked() {
    let mut harness = blocked_failure_reply().await;
    let started = Instant::now();
    harness.dispose().await;
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_connection_failed(harness).await;
}

async fn close_during_reconnect(stop_gateway: bool) {
    let (mut harness, mut controls) = start(Daemon::ReconnectStalled).await;
    assert_eq!(controls.next_method().await, "reconnecting");
    let reply = harness
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    assert_eq!(
        reply["error"]["data"]["code"], "daemon_unavailable",
        "{reply}"
    );
    if stop_gateway {
        harness.dispose().await;
    } else {
        harness.shutdown().await;
    }
    assert!(harness.read_until_close().await.is_empty());
    harness.finish().await;
    assert_eq!(controls.next_method().await, "closed");
}

#[tokio::test]
async fn client_eof_during_reconnect_ends_cleanly() {
    close_during_reconnect(false).await;
}

#[tokio::test]
async fn unloading_during_reconnect_ends_cleanly() {
    close_during_reconnect(true).await;
}

enum Shutdown {
    ClientEof,
    Unload,
    KeepReading,
}

async fn check_failure_replies(shutdown: Shutdown) {
    for buffer_size in [64, 64 * 1024] {
        let (mut harness, mut controls) =
            disable_provider(Daemon::DisconnectOnAttach, buffer_size).await;
        for (id, method, native) in [
            (10, "providers/list", "provider.routes.list"),
            (11, "session/list", "session.list"),
        ] {
            send(
                &mut harness.writer,
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":{}}),
            )
            .await;
            assert_eq!(controls.next_method().await, native);
        }
        let load_id = json!("3".repeat(2 * buffer_size));
        load_until_failure_stalls(&mut harness, load_id.clone()).await;
        for id in 20..=22 {
            send(
                &mut harness.writer,
                json!({"jsonrpc":"2.0","id":id,"method":"providers/list","params":{}}),
            )
            .await;
        }

        let close = async {
            match shutdown {
                Shutdown::ClientEof => harness.writer.shutdown().await.unwrap(),
                Shutdown::Unload => harness.mounted.take().unwrap().dispose().await.unwrap(),
                Shutdown::KeepReading => {}
            }
        };
        let mut output = String::new();
        let read = async {
            assert!(
                tokio::time::timeout(Duration::from_secs(1), &mut harness.finished)
                    .await
                    .is_err(),
                "the blocked failure reply must still be draining"
            );
            harness.peer.read_to_string(&mut output).await.unwrap();
        };
        timeout_at(harness.deadline, async {
            tokio::join!(close, read);
        })
        .await
        .unwrap();

        let mut expected = vec![
            load_id,
            json!(10),
            json!(11),
            json!(20),
            json!(21),
            json!(22),
        ];
        for line in output.split_inclusive('\n') {
            assert!(line.ends_with('\n'), "truncated reply: {line}");
            let reply: Value = serde_json::from_str(line).unwrap();
            let index = expected
                .iter()
                .position(|id| *id == reply["id"])
                .unwrap_or_else(|| panic!("unexpected or duplicate reply: {reply}"));
            expected.swap_remove(index);
            assert!(reply.get("result").is_none());
            assert_eq!(reply["error"]["code"], -32001);
            assert_eq!(reply["error"]["data"]["code"], "daemon_unavailable");
        }
        assert!(expected.is_empty(), "missing replies: {expected:?}");
        assert_connection_failed(harness).await;
    }
}

#[tokio::test(start_paused = true)]
async fn failure_answers_pending_and_new_requests_on_client_eof() {
    check_failure_replies(Shutdown::ClientEof).await;
}

#[tokio::test(start_paused = true)]
async fn failure_answers_pending_and_new_requests_on_unload() {
    check_failure_replies(Shutdown::Unload).await;
}

#[tokio::test(start_paused = true)]
async fn failure_answers_pending_and_new_requests_while_reading() {
    check_failure_replies(Shutdown::KeepReading).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_cancellation_during_disconnect_answers_once() {
    let id = "h".repeat(2048);
    for attempt in 1..=512 {
        let (mut harness, mut controls) =
            disable_provider(Daemon::DisconnectDuringHistory, 64 * 1024).await;
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":3,"method":"session/load",
                "params":{"sessionId":"session","cwd":"/tmp","mcpServers":[]}}),
        )
        .await;
        let loaded = harness.reply(3).await;
        assert!(loaded.get("result").is_some(), "{loaded}");
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":id,"method":"_lody/session/history/read",
                "params":{"sessionId":"session","version":2,"before":8,"through":8}}),
        )
        .await;
        assert_eq!(controls.next_method().await, "session.history");
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":id}}),
        )
        .await;
        controls.release.take().unwrap().send(()).unwrap();
        let mut output = String::new();
        timeout_at(harness.deadline, harness.peer.read_to_string(&mut output))
            .await
            .unwrap()
            .unwrap();
        assert!(
            !output.is_empty(),
            "missing history reply on connection {attempt}"
        );
        assert!(
            output.ends_with('\n'),
            "truncated history reply on connection {attempt}"
        );
        let reply: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(reply["id"], id);
        assert!(reply.get("result").is_none());
        if reply["error"]["code"] != -32800 {
            assert_eq!(reply["error"]["code"], -32001);
            assert_eq!(reply["error"]["data"]["code"], "daemon_unavailable");
        }
        assert_connection_failed(harness).await;
    }
}

#[tokio::test]
async fn v2_terminal_auth_preserves_the_v1_device_login_command() {
    let (mut harness, _controls) = start_with(
        Daemon::V2Auth,
        true,
        64 * 1024,
        "http://127.0.0.1:9/callback".into(),
    )
    .await;
    let init = harness
        .initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"client","version":"1"},
                "capabilities":{"auth":{"terminal":{}}}}),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], 2);
    assert_eq!(
        init["result"]["authMethods"],
        json!([{"type":"terminal","methodId":TERMINAL_ID,"name":"Fixture (device)",
            "args":["dimcode","--auth-setup",TERMINAL_ID]}])
    );
    harness.finish().await;
}

#[tokio::test]
async fn v2_auth_requires_logout_and_does_not_advertise_unavailable_routes() {
    let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let (mut harness, mut controls) = start_with(
        Daemon::V2Auth,
        true,
        64 * 1024,
        format!("http://{address}/callback"),
    )
    .await;
    let init = harness
        .initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
        )
        .await;
    assert_eq!(
        init["result"]["authMethods"],
        json!([{"type":"agent","methodId":PROVIDER_ID,"name":"Fixture (browser)"}])
    );
    assert!(init["result"]["capabilities"].get("providers").is_none());
    for method in [
        "providers/list",
        "providers/set",
        "providers/disable",
        "auth/status",
        "authenticate",
    ] {
        harness.request(2, method, json!({})).await;
        assert_eq!(harness.reply(2).await["error"]["code"], -32601, "{method}");
    }
    harness
        .request(3, "auth/login", json!({"methodId":"missing"}))
        .await;
    assert_eq!(harness.reply(3).await["error"]["code"], -32602);
    harness
        .request(4, "auth/login", json!({"methodId":PROVIDER_ID}))
        .await;
    assert_eq!(controls.next_method().await, "account.login.browser.begin");
    let mut callback = tokio::net::TcpStream::connect(address).await.unwrap();
    callback
        .write_all(b"GET /callback?code=fixture HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    assert_eq!(harness.reply(4).await["result"], json!({}));
    drop(callback);
    harness.request(5, "auth/logout", json!({})).await;
    assert_eq!(harness.reply(5).await["result"], json!({}));
    assert_eq!(controls.next_method().await, "account.logout");
    harness
        .request(6, "auth/login", json!({"methodId":PROVIDER_ID}))
        .await;
    assert_eq!(harness.reply(6).await["error"]["code"], -32000);
    harness.finish().await;
}

#[tokio::test]
async fn v2_close_cancels_permission_and_detaches_mcp_before_the_last_update_and_reply() {
    for method in ["session/close", "session/delete"] {
        let (mut harness, mut controls) =
            start_with(Daemon::V2Close, true, 64 * 1024, String::new()).await;
        let init = harness
            .initialize(
                1,
                json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
            )
            .await;
        assert_eq!(
            init["result"]["capabilities"]["session"],
            json!({"delete":{},"mcp":{"http":{}},"prompt":{"image":{},"embeddedContext":{}}})
        );
        harness.request(2,"session/new",json!({"cwd":"/tmp","mcpServers":[{"type":"http","name":"fixture","url":"http://127.0.0.1:1/mcp"}]})).await;
        assert_eq!(harness.reply(2).await["result"]["sessionId"], "session");
        let session = json!({"sessionId":"session"});
        for absent in ["tool_call/cancel", "terminal/cancel"] {
            harness.request(3, absent, session.clone()).await;
            assert_eq!(harness.reply(3).await["error"]["code"], -32601);
        }
        harness.request(4, "session/list", json!({})).await;
        let mut permission = None;
        let mut states = Vec::new();
        let mut listed = false;
        for _ in 0..4 {
            let frame = harness.frame().await;
            match frame["method"].as_str() {
                Some("session/request_permission") => permission = Some(frame),
                Some("session/update") => {
                    states.push(frame["params"]["update"].clone());
                }
                _ => {
                    assert_eq!(frame["id"], 4);
                    listed = true;
                }
            }
        }
        assert!(listed);
        assert_eq!(
            states,
            ["running", "requires_action"].map(|state| json!({
                "sessionUpdate":"state_update","state":state,"background":[]
            }))
        );
        let permission = permission.unwrap();
        harness.request(5, method, session.clone()).await;
        let cancelled = harness.frame().await;
        assert_eq!(cancelled["method"], "$/cancel_request");
        assert_eq!(cancelled["params"]["requestId"], permission["id"]);
        assert_eq!(controls.next_method().await, "session.mcp_temporary.detach");
        assert_eq!(
            controls.next_method().await,
            if method == "session/close" {
                "session.detach"
            } else {
                "session.delete"
            }
        );
        harness.request(6, "session/list", json!({})).await;
        let tool_id = json!(["main", "model", "command"]).to_string();
        assert_eq!(
            permission["params"]["subject"]["toolCall"]["toolCallId"],
            tool_id
        );
        let mut settled = false;
        let mut updated = false;
        let mut closed = false;
        let mut listed = false;
        for _ in 0..4 {
            let frame = harness.frame().await;
            if frame["method"] == "session/update" {
                assert!(!closed);
                if !settled {
                    assert_eq!(
                        frame["params"]["update"],
                        json!({
                            "sessionUpdate":"tool_call_update","toolCallId":tool_id,"status":"cancelled"
                        })
                    );
                    settled = true;
                    continue;
                }
                assert_eq!(
                    frame["params"]["update"],
                    json!({"sessionUpdate":"state_update","state":"idle","stopReason":"cancelled","background":[]})
                );
                updated = true;
            } else if frame["id"] == 5 {
                assert!(updated);
                assert_eq!(frame["result"], json!({}));
                closed = true;
            } else {
                assert_eq!(frame["id"], 6);
                listed = true;
            }
        }
        assert!(updated && closed && listed);
        harness.request(7, "session/list", json!({})).await;
        assert_eq!(harness.frame().await["id"], 7);
        harness.finish().await;
    }
}

async fn v1_attach(controls: &mut Controls, through: u64, turn_running: bool, events: &[Value]) {
    loop {
        let call = timeout_at(controls.deadline, controls.native.recv())
            .await
            .unwrap()
            .unwrap();
        let result = match call["method"].as_str().unwrap() {
            "session.attach" => json!({"sequence":through}),
            "session.branches" => json!({"branches":[]}),
            "session.history" => {
                json!({"events":events,"through":through,"nextBefore":events.first().map(|e| &e["sequence"]),"nextAfter":through,"done":true})
            }
            "session.turn.get" => {
                let turn =
                    turn_running.then(|| json!({"turnId":"other","sequence":7,"ended":false}));
                json!({"branchId":"main","through":through,"turn":turn,"output":null})
            }
            other => panic!("unexpected setup call {other}"),
        };
        controls
            .frames
            .send(json!({"jsonrpc":"2.0","id":call["id"],"result":result}))
            .unwrap();
        if call["method"] == "session.turn.get" {
            break;
        }
    }
}

async fn v1_reconnect(
    harness: &mut Harness,
    controls: &mut Controls,
    turn_running: bool,
    history: &[Value],
) {
    let applied = history.last().unwrap();
    let through = applied["sequence"].as_u64().unwrap();
    controls.frames.send(json!("fixture")).unwrap();
    v1_attach(controls, through, turn_running, history).await;
    let selected = timeout_at(controls.deadline, controls.native.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(selected["method"], "session.turn.get");
    assert_eq!(selected["params"]["inputId"], applied["data"]["input_id"]);
    controls
        .frames
        .send(json!({
            "jsonrpc":"2.0","id":selected["id"],
            "result":{"branchId":"main","through":through,"turn":null,"output":null}
        }))
        .unwrap();
    loop {
        let frame = harness.frame().await;
        assert_eq!(frame["method"], "session/update", "{frame}");
        if frame["params"]["update"]["_meta"]["dim/history"]["replace"] == true {
            break;
        }
    }
}

async fn v1_script_session(turn_running: bool) -> (Harness, Controls, Value) {
    let (mut harness, mut controls) = start(Daemon::Script).await;
    let init = harness
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    assert_eq!(init["result"]["protocolVersion"], 1);
    harness
        .request(2, "session/new", json!({"cwd":"/tmp","mcpServers":[]}))
        .await;
    let create = timeout_at(controls.deadline, controls.native.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(create["method"], "session.create");
    controls
        .frames
        .send(json!({"jsonrpc":"2.0","id":create["id"],"result":{"sessionId":"session"}}))
        .unwrap();
    v1_attach(&mut controls, 8, turn_running, &[]).await;
    let created = harness.reply(2).await;
    assert_eq!(created["result"]["sessionId"], "session");
    harness
        .request(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"queued"}]}),
        )
        .await;
    let submit = timeout_at(controls.deadline, controls.native.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(submit["method"], "session.submit");
    let input = json!({
        "id":"orig","sequence":9,"create_at":1,"type":"input","name":"message",
        "data":{"submission_id":submit["params"]["submissionId"],"user":{"content":[{"type":"text","text":"queued"}]},"mode":"queue"}
    });
    controls
        .frames
        .send(json!({"jsonrpc":"2.0","id":submit["id"],"result":{"event":input}}))
        .unwrap();
    controls
        .frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":"main","event":input}}))
        .unwrap();
    (harness, controls, input)
}

fn script_event(seq: u64, id: &str, kind: &str, name: &str, data: Value) -> Value {
    json!({
        "jsonrpc":"2.0","method":"session.event",
        "params":{
            "sessionId":"session","branchId":"main",
            "event":{"id":id,"sequence":seq,"create_at":1,"type":kind,"name":name,"data":data}
        }
    })
}

fn script_replaced(seq: u64, old: &str, new: &str) -> Value {
    json!({
        "jsonrpc":"2.0","method":"session.event",
        "params":{
            "sessionId":"session","branchId":"main",
            "event":{"id":format!("del-{seq}"),"sequence":seq,"create_at":1,"type":"input","name":"deleted","data":{"input_id":old},"replacedBy":new}
        }
    })
}

async fn v1_cancel(harness: &mut Harness) {
    send(
        &mut harness.writer,
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}}),
    )
    .await;
}

async fn v1_sync(harness: &mut Harness, controls: &mut Controls, revision: u64) {
    let title = format!("sync-{revision}");
    controls
        .frames
        .send(json!({
            "jsonrpc":"2.0","method":"session.notice",
            "params":{
                "sessionId":"session","source":"SessionStore","kind":"title",
                "data":{"title":title,"titleRevision":revision,"titleSource":"user"}
            }
        }))
        .unwrap();
    loop {
        let frame = harness.frame().await;
        if frame["method"] == "session/update"
            && frame["params"]["update"]["sessionUpdate"] == "session_info_update"
            && frame["params"]["update"]["title"] == title
        {
            break;
        }
        assert_eq!(
            frame["method"], "session/update",
            "unexpected frame {frame}"
        );
    }
    assert!(
        controls.native.try_recv().is_err(),
        "unexpected native call before sync-{revision}"
    );
}

fn v1_steer_events() -> [Value; 3] {
    [
        script_event(
            10,
            "steered",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"steered"}]},"mode":"steer"}),
        ),
        script_replaced(11, "orig", "steered"),
        script_event(
            12,
            "applied",
            "input",
            "applied",
            json!({"input_id":"steered","mode":"steer"}),
        ),
    ]
}

#[tokio::test]
async fn v1_steered_prompt_cancel_before_consumption_leaves_running_turn_alone() {
    #[derive(Clone, Copy)]
    enum Order {
        AppliedBeforeCancel,
        AppliedBeforeReconnect,
        AppliedDuringReconnect,
        ReleaseBeforeNotHeld,
        NotHeldBeforeRelease,
        NotHeldBeforeSecondApplied,
    }
    for order in [
        Order::AppliedBeforeCancel,
        Order::AppliedBeforeReconnect,
        Order::AppliedDuringReconnect,
        Order::ReleaseBeforeNotHeld,
        Order::NotHeldBeforeRelease,
        Order::NotHeldBeforeSecondApplied,
    ] {
        let (mut harness, mut controls, input) = v1_script_session(true).await;
        let [steered, deleted, applied] = v1_steer_events();
        let replace = |controls: &Controls| {
            controls.frames.send(steered.clone()).unwrap();
            controls.frames.send(deleted.clone()).unwrap();
        };
        let steer_events = |controls: &Controls| {
            replace(controls);
            controls.frames.send(applied.clone()).unwrap();
        };
        match order {
            Order::AppliedBeforeCancel
            | Order::AppliedBeforeReconnect
            | Order::AppliedDuringReconnect => {
                replace(&controls);
                if !matches!(order, Order::AppliedDuringReconnect) {
                    controls.frames.send(applied.clone()).unwrap();
                }
                v1_sync(&mut harness, &mut controls, 1).await;
                if !matches!(order, Order::AppliedBeforeCancel) {
                    let history = [
                        input,
                        steered["params"]["event"].clone(),
                        deleted["params"]["event"].clone(),
                        applied["params"]["event"].clone(),
                    ];
                    v1_reconnect(&mut harness, &mut controls, true, &history).await;
                }
                v1_cancel(&mut harness).await;
            }
            Order::ReleaseBeforeNotHeld => {
                v1_sync(&mut harness, &mut controls, 1).await;
                v1_cancel(&mut harness).await;
                let w = timeout_at(controls.deadline, controls.native.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(w["method"], "session.input.withdraw");
                assert_eq!(w["params"]["inputId"], "orig");
                steer_events(&controls);
                v1_sync(&mut harness, &mut controls, 2).await;
                controls
                    .frames
                    .send(json!({"jsonrpc":"2.0","id":w["id"],"result":{"status":"notHeld"}}))
                    .unwrap();
            }
            Order::NotHeldBeforeRelease => {
                v1_sync(&mut harness, &mut controls, 1).await;
                v1_cancel(&mut harness).await;
                let w = timeout_at(controls.deadline, controls.native.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(w["method"], "session.input.withdraw");
                assert_eq!(w["params"]["inputId"], "orig");
                controls
                    .frames
                    .send(json!({"jsonrpc":"2.0","id":w["id"],"result":{"status":"notHeld"}}))
                    .unwrap();
                v1_sync(&mut harness, &mut controls, 2).await;
                steer_events(&controls);
                let w2 = timeout_at(controls.deadline, controls.native.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(w2["method"], "session.input.withdraw");
                assert_eq!(w2["params"]["inputId"], "steered");
                controls
                    .frames
                    .send(json!({"jsonrpc":"2.0","id":w2["id"],"result":{"status":"notHeld"}}))
                    .unwrap();
            }
            Order::NotHeldBeforeSecondApplied => {
                v1_sync(&mut harness, &mut controls, 1).await;
                v1_cancel(&mut harness).await;
                let w = timeout_at(controls.deadline, controls.native.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(w["method"], "session.input.withdraw");
                controls
                    .frames
                    .send(json!({"jsonrpc":"2.0","id":w["id"],"result":{"status":"notHeld"}}))
                    .unwrap();
                replace(&controls);
                let w2 = timeout_at(controls.deadline, controls.native.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(w2["method"], "session.input.withdraw");
                assert_eq!(w2["params"]["inputId"], "steered");
                controls
                    .frames
                    .send(json!({"jsonrpc":"2.0","id":w2["id"],"result":{"status":"notHeld"}}))
                    .unwrap();
                v1_sync(&mut harness, &mut controls, 2).await;
                controls.frames.send(applied).unwrap();
            }
        }
        let reply = tokio::select! {
            reply = harness.reply(3) => reply,
            call = controls.native.recv() => panic!("unexpected native call: {call:?}"),
        };
        assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
        assert_eq!(
            reply["result"]["_meta"]["dim"]["nativeCancellation"], "unconfirmed",
            "{reply}"
        );
        v1_sync(&mut harness, &mut controls, 3).await;
        controls
            .frames
            .send(script_event(
                13,
                "consumed",
                "input",
                "consumed",
                json!({"input_id":"steered"}),
            ))
            .unwrap();
        controls
            .frames
            .send(script_event(
                14,
                "end",
                "turn",
                "end",
                json!({"turn_id":"other","status":"completed","reason":"end_turn"}),
            ))
            .unwrap();
        v1_sync(&mut harness, &mut controls, 4).await;
        harness.shutdown().await;
        let trailing = harness.read_until_close().await;
        assert!(
            trailing.iter().all(|f| f.get("id") != Some(&json!(3))),
            "duplicate prompt reply: {trailing:?}"
        );
        harness.finish().await;
    }
}

#[tokio::test]
async fn v1_steered_prompt_cancel_after_consumption_stops_the_turn() {
    let (mut harness, mut controls, _) = v1_script_session(true).await;
    for event in v1_steer_events() {
        controls.frames.send(event).unwrap();
    }
    controls
        .frames
        .send(script_event(
            13,
            "consumed",
            "input",
            "consumed",
            json!({"input_id":"steered"}),
        ))
        .unwrap();
    v1_sync(&mut harness, &mut controls, 1).await;
    v1_cancel(&mut harness).await;
    let stop = timeout_at(controls.deadline, controls.native.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stop["method"], "session.stop");
    controls
        .frames
        .send(json!({"jsonrpc":"2.0","id":stop["id"],"result":{}}))
        .unwrap();
    controls
        .frames
        .send(script_event(
            14,
            "end",
            "turn",
            "end",
            json!({"turn_id":"other","status":"cancelled","reason":"interrupted"}),
        ))
        .unwrap();
    let reply = harness.reply(3).await;
    assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
    assert!(
        reply["result"]["_meta"]["dim"]["nativeCancellation"].is_null(),
        "{reply}"
    );
    harness.shutdown().await;
    let trailing = harness.read_until_close().await;
    assert!(
        trailing.iter().all(|f| f.get("id") != Some(&json!(3))),
        "duplicate prompt reply: {trailing:?}"
    );
    harness.finish().await;
}

#[tokio::test]
async fn v1_idle_released_prompt_cancel_before_turn_start_still_stops() {
    #[derive(Clone, Copy)]
    enum Order {
        AppliedBeforeCancel,
        AppliedBeforeReconnect,
        AppliedDuringReconnect,
        AppliedBeforeNotHeld,
        NotHeldBeforeApplied,
    }
    for order in [
        Order::AppliedBeforeCancel,
        Order::AppliedBeforeReconnect,
        Order::AppliedDuringReconnect,
        Order::AppliedBeforeNotHeld,
        Order::NotHeldBeforeApplied,
    ] {
        let (mut harness, mut controls, input) = v1_script_session(false).await;
        let applied = script_event(
            10,
            "applied",
            "input",
            "applied",
            json!({"input_id":"orig","mode":"queue"}),
        );
        match order {
            Order::AppliedBeforeCancel
            | Order::AppliedBeforeReconnect
            | Order::AppliedDuringReconnect => {
                if !matches!(order, Order::AppliedDuringReconnect) {
                    controls.frames.send(applied.clone()).unwrap();
                }
                v1_sync(&mut harness, &mut controls, 1).await;
                if !matches!(order, Order::AppliedBeforeCancel) {
                    let history = [input, applied["params"]["event"].clone()];
                    v1_reconnect(&mut harness, &mut controls, false, &history).await;
                }
                v1_cancel(&mut harness).await;
            }
            Order::AppliedBeforeNotHeld => {
                v1_sync(&mut harness, &mut controls, 1).await;
                v1_cancel(&mut harness).await;
                let w = timeout_at(controls.deadline, controls.native.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(w["method"], "session.input.withdraw");
                assert_eq!(w["params"]["inputId"], "orig");
                controls.frames.send(applied).unwrap();
                v1_sync(&mut harness, &mut controls, 2).await;
                controls
                    .frames
                    .send(json!({"jsonrpc":"2.0","id":w["id"],"result":{"status":"notHeld"}}))
                    .unwrap();
            }
            Order::NotHeldBeforeApplied => {
                v1_sync(&mut harness, &mut controls, 1).await;
                v1_cancel(&mut harness).await;
                let w = timeout_at(controls.deadline, controls.native.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(w["method"], "session.input.withdraw");
                assert_eq!(w["params"]["inputId"], "orig");
                controls
                    .frames
                    .send(json!({"jsonrpc":"2.0","id":w["id"],"result":{"status":"notHeld"}}))
                    .unwrap();
                v1_sync(&mut harness, &mut controls, 2).await;
                controls.frames.send(applied).unwrap();
            }
        }
        let stop = timeout_at(controls.deadline, controls.native.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stop["method"], "session.stop");
        controls
            .frames
            .send(json!({"jsonrpc":"2.0","id":stop["id"],"result":{}}))
            .unwrap();
        let reply = harness.reply(3).await;
        assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
        assert!(
            reply["result"]["_meta"]["dim"]["nativeCancellation"].is_null(),
            "{reply}"
        );
        harness.shutdown().await;
        let trailing = harness.read_until_close().await;
        assert!(
            trailing.iter().all(|f| f.get("id") != Some(&json!(3))),
            "duplicate prompt reply: {trailing:?}"
        );
        harness.finish().await;
    }
}

#[tokio::test]
async fn oversized_frame_returns_frame_too_large_and_keeps_serving_session_list() {
    let (mut harness, mut controls) = start(Daemon::Script).await;
    let init = harness.initialize(1, json!({"protocolVersion": 1})).await;
    assert!(init.get("result").is_some(), "{init}");

    let payload = "x".repeat(16 * 1024 * 1024 + 1024);
    let oversized = format!(
        concat!(
            "{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"session/prompt\",",
            "\"params\":{{\"huge\":\"{}\"}}}}\n",
        ),
        payload,
    );
    harness
        .writer
        .write_all(oversized.as_bytes())
        .await
        .unwrap();
    harness.writer.flush().await.unwrap();

    let too_large = harness.frame().await;
    assert_eq!(
        too_large,
        json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": {
                "code": -32600,
                "message": "ACP frame exceeds 16 MiB limit",
                "data": {
                    "code": "frame_too_large",
                    "maxBytes": 16_777_216
                }
            }
        })
    );

    harness.request(4, "session/list", json!({})).await;
    let native = timeout_at(controls.deadline, controls.native.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(native["method"], "session.list");
    controls
        .frames
        .send(json!({"jsonrpc": "2.0", "id": native["id"], "result": []}))
        .unwrap();
    let listed = harness.reply(4).await;
    assert_eq!(listed["result"], json!({"sessions": []}), "{listed}");
    harness.finish().await;
}

#[tokio::test]
async fn no_available_model_returns_actionable_setup_guidance() {
    let (mut harness, mut controls) = start(Daemon::Script).await;
    let init = harness.initialize(1, json!({"protocolVersion": 1})).await;
    assert!(init.get("result").is_some(), "{init}");

    let cwd = harness._home.path().canonicalize().unwrap();
    harness
        .request(2, "session/new", json!({"cwd": cwd, "mcpServers": []}))
        .await;
    let create = timeout_at(controls.deadline, controls.native.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(create["method"], "session.create");
    controls
        .frames
        .send(json!({
            "jsonrpc": "2.0",
            "id": create["id"],
            "error": {
                "code": -32000,
                "message": "No available model",
                "data": { "appError": "provider_failed" }
            }
        }))
        .unwrap();

    let reply = harness.reply(2).await;
    let expected_message = concat!(
        "No available model; configure a provider with 'dimcode login' ",
        "or pass '--model-config PATH'",
    );
    assert_eq!(
        reply["error"],
        json!({
            "code": -32001,
            "message": expected_message,
            "data": {
                "code": "no_available_model",
                "nativeAppError": "provider_failed"
            }
        }),
        "{reply}"
    );
    harness.finish().await;
}

#[path = "protocol_flow/prompts.rs"]
mod prompts;
#[path = "protocol_flow/url_login.rs"]
mod url_login;
