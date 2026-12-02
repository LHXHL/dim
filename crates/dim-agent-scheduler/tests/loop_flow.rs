//! Bounded scheduling, delivery, migration and recovery through the App Server (§12).
use dim_agent_capabilities::{defaults, history::HistoryRenderer, host::*};
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_agent_types::*;
use dim_app_server::{RunningServer, ServerConfig, serve};
use dim_client::{Client, ConnectionConfig, Server};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// Replies with queued tool batches, then with text; keeps every request. A
/// request whose rendered text contains `hold` waits until `release`, the way
/// `support::Script` does (support/mod.rs).
#[derive(Default)]
struct Script {
    batches: Mutex<VecDeque<Vec<ToolCall>>>,
    requests: Mutex<Vec<Arc<ModelRequest>>>,
    held: Mutex<Option<String>>,
    release: tokio::sync::Notify,
}

impl Script {
    fn push(&self, calls: Vec<ToolCall>) {
        self.batches.lock().unwrap().push_back(calls);
    }
    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    /// Holds every request whose rendered text contains `marker`.
    fn hold(&self, marker: &str) {
        *self.held.lock().unwrap() = Some(marker.to_owned());
    }
    fn release(&self) {
        *self.held.lock().unwrap() = None;
        self.release.notify_waiters();
    }
    /// The text and error flag of the result for `id`, as the model reads them.
    fn tool_result(&self, id: &str) -> Option<(String, bool)> {
        self.requests.lock().unwrap().iter().find_map(|request| {
            request.messages.iter().find_map(|message| {
                let MessageContent::Parts(parts) = &message.content else {
                    return None;
                };
                parts.iter().find_map(|part| match part {
                    MessagePart::ToolResult {
                        tool_use_id,
                        content: ToolContent::Text(text),
                        is_error,
                        ..
                    } if tool_use_id == id => Some((text.clone(), is_error == &Some(true))),
                    _ => None,
                })
            })
        })
    }
}

impl ModelDriver for Script {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let rendered = format!("{request:?}");
            self.requests.lock().unwrap().push(request);
            loop {
                let released = self.release.notified();
                let held = self
                    .held
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|marker| rendered.contains(marker.as_str()));
                if !held {
                    break;
                }
                tokio::select! {
                    _ = released => {}
                    _ = cancel.cancelled() => break,
                }
            }
            let id = format!("m{}", self.count());
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: id.clone(),
            })];
            let reason = match self.batches.lock().unwrap().pop_front() {
                Some(calls) => {
                    for call in calls {
                        chunks.push(Ok(ModelChunk::ToolStart {
                            id: call.id.clone(),
                            name: call.name.clone(),
                        }));
                        chunks.push(Ok(ModelChunk::ToolUse(call)));
                    }
                    ModelStopReason::ToolUse
                }
                None => {
                    chunks.push(Ok(ModelChunk::Text("done".into())));
                    chunks.push(Ok(ModelChunk::TextEnd));
                    ModelStopReason::EndTurn
                }
            };
            chunks.push(Ok(ModelChunk::MessageStop {
                message_id: id,
                reason,
            }));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir_all(home.path().join("scheduler")).unwrap();
    home
}

async fn start(home: &Path, model: Arc<Script>) -> RunningServer {
    start_armed(home, model, |_| {}).await
}

/// [`start`] with the server's hooks armed before it starts, so a startup pass
/// cannot run before the test's seam is in force.
async fn start_armed(
    home: &Path,
    model: Arc<Script>,
    arm: impl FnOnce(&Arc<dim_agent_scheduler::testing::Holds>),
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    let holds = Arc::new(dim_agent_scheduler::testing::Holds::default());
    arm(&holds);
    dim_agent_scheduler::install_with_testing(
        &mut builder,
        dim_agent_scheduler::SchedulerTexts::default(),
        dim_agent_scheduler::testing::TestingOptions {
            holds,
            clock: dim_agent_scheduler::testing::clock(home),
            signals: dim_agent_scheduler::testing::signals(home),
        },
    )
    .expect("the built-in texts are valid");
    serve(
        builder,
        ServerConfig {
            startup_timeout: Duration::from_secs(60),
            database_path: Some(home.join("dimcode.sqlite")),
            product_home: Some(home.to_owned()),
            unix_path: Some(home.join("native.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

/// A connected client with the fixture model selected; a restarted server
/// keeps the selection.
async fn connect(server: &RunningServer) -> Client {
    let config = ConnectionConfig {
        endpoint: server.unix_path.clone().unwrap(),
        server: Server {
            program: std::env::current_exe().unwrap(),
            embedded: false,
        },
        profile: None,
        client_kind: "cli",
        client_name: "loop-test",
        protocol_version: 4,
    };
    let mut client = Client::connect(&config).await.unwrap();
    let created = client
        .rpc(
            "provider.create",
            json!({"providerId": "018ec73f-0000-7000-8000-000000000008", "displayName": "Fixture",
                "connection": {"driverKind": "openai-compatible", "baseUrl": "http://localhost/v1",
                    "auth": {"type": "anonymous"}},
                "models": [{"modelId": "fixture", "displayName": "Fixture", "status": "active",
                    "capabilities": dim_agent_types::CatalogCapabilities::with_limits(128_000, 16_384)}],
                "enabled": true}),
        )
        .await;
    if created.is_ok() {
        client
            .rpc(
                "provider.select",
                json!({"providerId": "018ec73f-0000-7000-8000-000000000008", "modelId": "fixture"}),
            )
            .await
            .unwrap();
    }
    client
}

/// An interactive leader Session (unless `interactive` is false) mounting
/// exactly `tools`, in the project at `cwd`.
async fn create_session(
    client: &mut Client,
    cwd: &Path,
    tools: &[&str],
    interactive: bool,
) -> String {
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": cwd,
                "tools": tools,
                "interactive": interactive,
                "permissionPolicy": {"preset": "full-access", "allowedTools": [], "disallowedTools": []}
            }),
        )
        .await
        .unwrap();
    created["sessionId"].as_str().unwrap().to_owned()
}

async fn history(client: &mut Client, session_id: &str) -> Vec<Value> {
    history_on(client, session_id, "main").await
}

/// Every event of one named branch, in order.
async fn history_on(client: &mut Client, session_id: &str, branch_id: &str) -> Vec<Value> {
    let page: Value = client
        .rpc(
            "session.history",
            json!({"sessionId": session_id, "branchId": branch_id, "after": 0, "limit": 256}),
        )
        .await
        .unwrap();
    page["events"].as_array().cloned().unwrap_or_default()
}

/// The branch can receive another recurring round once its queue released this input.
async fn wait_consumed(client: &mut Client, session: &str, input: &Value) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !history(client, session).await.iter().any(|event| {
            event["type"] == "input"
                && event["name"] == "consumed"
                && event["data"]["input_id"] == *input
        }) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the branch consumed the previous round");
}

/// The loop rounds the branch has recorded, in order.
fn loop_rounds(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|event| {
            event["type"] == "input"
                && event["name"] == "message"
                && event["data"]["blocks"].as_array().is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block["text"]
                            .as_str()
                            .is_some_and(|text| text.contains("dim-scheduler kind=\"loop\""))
                    })
                })
        })
        .cloned()
        .collect()
}

/// The `<dim-scheduler kind="loop" ...>` marker of one round's input.
fn marker_of(event: &Value) -> String {
    event["data"]["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|block| block["text"].as_str())
        .expect("an input carries a text block")
        .to_owned()
}

/// The stored loop records, as the file holds them.
fn stored_loops(home: &Path) -> Vec<Value> {
    let path = home.join("scheduler/loops.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    let inner: Value = serde_json::from_str(envelope["text"].as_str().unwrap()).unwrap();
    inner["loops"].as_array().cloned().unwrap_or_default()
}

/// Rewrites the loop store as a crash or another process would leave it.
fn edit_loops(home: &Path, change: impl FnOnce(&mut Vec<Value>)) {
    let path = home.join("scheduler/loops.json");
    let mut inner: Value = match std::fs::read(&path) {
        Ok(bytes) => {
            let envelope: Value = serde_json::from_slice(&bytes).unwrap();
            serde_json::from_str(envelope["text"].as_str().unwrap()).unwrap()
        }
        Err(_) => json!({"version": 1, "loops": []}),
    };
    change(inner["loops"].as_array_mut().unwrap());
    write_loop_file(home, &inner);
}

fn write_loop_file(home: &Path, document: &Value) {
    let envelope = json!({"version":1,"text":document.to_string()});
    std::fs::write(
        home.join("scheduler/loops.json"),
        serde_json::to_vec(&envelope).unwrap(),
    )
    .unwrap();
}

async fn wait_for(description: &str, mut check: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {description}"));
}
/// A loop's round 1 is delivered at once, through the delivery path, with the
/// marker that names the loop and round 1. It is not a plain user message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_delivers_round_one_with_the_loop_marker() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;

    let created: Value = client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "branchId": "main", "prompt": "check the deploy"}),
        )
        .await
        .unwrap();
    let loop_id = created["loop"]["loopId"].as_str().unwrap().to_owned();
    assert_eq!(created["loop"]["state"], "running");

    wait_for("round 1 to settle", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["round"] == json!(2))
    })
    .await;

    let rounds = loop_rounds(&history(&mut client, &session).await);
    assert_eq!(rounds.len(), 1, "round 1 is delivered exactly once");
    let marker = marker_of(&rounds[0]);
    assert!(
        marker.contains(&format!("loop=\"{loop_id}\"")) && marker.contains("round=\"1\""),
        "the marker names the loop and its round: {marker}"
    );
}

/// The default client recurrence automatically delivers the next ten-minute window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_default_loop_continues_and_stop_is_idempotent() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;

    let created: Value = client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": "poll the build"}),
        )
        .await
        .unwrap();
    let loop_id = created["loop"]["loopId"].as_str().unwrap().to_owned();

    wait_for("the automatic next window", || {
        stored_loops(home.path())[0]["round"] == 2
    })
    .await;
    let stored = &stored_loops(home.path())[0];
    assert_eq!(stored["cadence"]["every_seconds"], 600);
    wait_consumed(&mut client, &session, &stored["last_input_id"]).await;
    let due = stored["next_at"].as_str().unwrap().parse().unwrap();
    dim_agent_scheduler::testing::clock(home.path()).advance_to(due);
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    wait_for("the second round", || {
        stored_loops(home.path())[0]["round"] == 3
    })
    .await;
    assert_eq!(loop_rounds(&history(&mut client, &session).await).len(), 2);

    let first: Value = client
        .rpc(
            "session.loop.stop",
            json!({"sessionId": session, "loopId": loop_id}),
        )
        .await
        .unwrap();
    assert_eq!(first["loop"]["state"], "stopped");
    assert!(
        first["loop"]["settledAt"].is_string(),
        "a terminal loop carries settledAt"
    );
    let settled_at = first["loop"]["settledAt"].clone();

    let second: Value = client
        .rpc(
            "session.loop.stop",
            json!({"sessionId": session, "loopId": loop_id}),
        )
        .await
        .unwrap();
    assert_eq!(second["loop"]["state"], "stopped");
    assert_eq!(
        second["loop"]["settledAt"], settled_at,
        "a second stop rewrites nothing"
    );
    assert_eq!(second["settled"], json!(false));
    assert!(
        client
            .rpc(
                "session.loop.update",
                json!({"sessionId":session,"loopId":loop_id,"prompt":"revive"})
            )
            .await
            .is_err()
    );
    assert_eq!(stored_loops(home.path())[0]["state"], "stopped");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_client_interval_starts_immediately_and_updates_reanchor() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &["loop"], true).await;

    let created = client
        .rpc(
            "session.loop.start",
            json!({"sessionId":session,"prompt":"poll the build","everySeconds":600}),
        )
        .await
        .unwrap()["loop"]
        .clone();
    let loop_id = &created["loopId"];
    wait_for("the immediate round", || {
        stored_loops(home.path())[0]["round"] == 2
    })
    .await;
    let record = &stored_loops(home.path())[0];
    let first = created["nextAt"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();
    let next = record["next_at"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();
    assert_eq!(next.duration_since(first).as_secs(), 600);
    let edit = client
        .rpc(
            "session.loop.update",
            json!({"sessionId":session,"loopId":loop_id,"prompt":"new prompt"}),
        )
        .await
        .unwrap();
    assert_eq!(edit["loop"]["nextAt"], record["next_at"]);
    let clock = dim_agent_scheduler::testing::clock(home.path());
    clock.advance(jiff::SignedDuration::from_secs(130));
    let edit = client
        .rpc(
            "session.loop.update",
            json!({"sessionId":session,"loopId":loop_id,"schedule":{"every_minutes":3}}),
        )
        .await
        .unwrap();
    let new_due = edit["loop"]["nextAt"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();
    assert!((178..=180).contains(&new_due.duration_since(clock.now()).as_secs()));
    assert_eq!(edit["loop"]["expiresAt"], created["expiresAt"]);
    let rounded = client
        .rpc(
            "session.loop.start",
            json!({"sessionId":session,"prompt":"rounded","everySeconds":61}),
        )
        .await
        .unwrap();
    assert_eq!(rounded["loop"]["cadence"]["every_seconds"], 120);
    for interval in [0, 604801, u64::MAX] {
        assert!(
            client
                .rpc(
                    "session.loop.start",
                    json!({"sessionId":session,"prompt":"invalid","everySeconds":interval})
                )
                .await
                .is_err()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_deadlines_and_the_ninth_live_loop_leave_the_file_unchanged() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;
    let valid = json!({"sessionId":session,"prompt":"check","schedule":{"after_minutes":10079}});
    let first = client
        .rpc("session.loop.start", valid.clone())
        .await
        .unwrap();
    let equal = json!({"sessionId":session,"prompt":"check","schedule":{"after_minutes":10080}});
    assert!(client.rpc("session.loop.start", equal).await.is_err());
    for _ in 1..8 {
        client
            .rpc("session.loop.start", valid.clone())
            .await
            .unwrap();
    }
    let path = home.path().join("scheduler/loops.json");
    let before = std::fs::read(&path).unwrap();
    assert!(
        client
            .rpc("session.loop.start", valid.clone())
            .await
            .is_err()
    );
    let id = &first["loop"]["loopId"];
    let expiry = &first["loop"]["expiresAt"];
    for schedule in [
        json!({"at":expiry}),
        json!({"at":"2000-01-01T00:00:00Z"}),
        json!({"after_minutes":10081}),
        json!({"cron":"0 * * * *"}),
    ] {
        assert!(
            client
                .rpc(
                    "session.loop.update",
                    json!({"sessionId":session,"loopId":id,"prompt":"wrong","schedule":schedule})
                )
                .await
                .is_err()
        );
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
    client
        .rpc(
            "session.loop.stop",
            json!({"sessionId":session,"loopId":id}),
        )
        .await
        .unwrap();
    client.rpc("session.loop.start", valid).await.unwrap();
    assert_eq!(stored_loops(home.path()).len(), 9);
}

/// An expired loop settles `expired` and delivers nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_loop_settles_expired() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;

    client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": "watch"}),
        )
        .await
        .unwrap();
    wait_for("the loop file", || !stored_loops(home.path()).is_empty()).await;

    // An hour out, so the expiry below is reached by the advance and by no real
    // wait the row could take.
    let past = (dim_agent_scheduler::testing::clock(home.path()).now()
        + jiff::SignedDuration::from_secs(3600))
    .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
    .to_string();
    edit_loops(home.path(), |loops| {
        loops[0]["expires_at"] = json!(past);
    });
    dim_agent_scheduler::testing::clock(home.path()).advance(jiff::SignedDuration::from_secs(3610));
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    wait_for("expiry", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["state"] == json!("expired"))
    })
    .await;
}

/// A loop whose branch is gone settles `stopped` and records the code.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gone_branch_settles_stopped() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;

    client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": "watch"}),
        )
        .await
        .unwrap();
    wait_for("the first round", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["round"] == json!(2))
    })
    .await;

    // A branch that does not exist answers `branch_missing`, as a deleted
    // target would. The window is an hour out, so only the advance reaches it.
    let at = (dim_agent_scheduler::testing::clock(home.path()).now()
        + jiff::SignedDuration::from_secs(3600))
    .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
    .to_string();
    edit_loops(home.path(), |loops| {
        loops[0]["branch_id"] = json!("gone-branch");
        loops[0]["state"] = json!("running");
        loops[0]["next_at"] = json!(at);
        loops[0]["delivering_round"] = Value::Null;
    });
    dim_agent_scheduler::testing::clock(home.path()).advance(jiff::SignedDuration::from_secs(3610));
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    wait_for("a stopped loop", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["state"] == json!("stopped"))
    })
    .await;
    let record = &stored_loops(home.path())[0];
    assert!(
        record["stopped_reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "the code that stopped it is recorded: {record}"
    );
}

/// A v1 one-shot accepted before a crash settles done even after expiry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_settles_a_delivering_round_by_lookup() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;

    client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": "watch"}),
        )
        .await
        .unwrap();
    wait_for("round 1", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["round"] == json!(2))
    })
    .await;
    let delivered = loop_rounds(&history(&mut client, &session).await).len();
    assert_eq!(delivered, 1);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let mut record = stored_loops(home.path()).remove(0);
    record["round"] = json!(1);
    record["delivering_round"] = json!(1);
    record["cadence"] = json!({"kind":"self_paced"});
    record["next_at"] = Value::Null;
    record["last_round_at"] = Value::Null;
    let expiry = record["expires_at"].as_str().unwrap().parse().unwrap();
    dim_agent_scheduler::testing::clock(home.path()).advance_to(expiry);
    write_loop_file(home.path(), &json!({"version":1,"loops":[record]}));

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    wait_for("the lookup pass to settle the round", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["delivering_round"].is_null())
    })
    .await;
    let recovered = &stored_loops(home.path())[0];
    assert_eq!(recovered["state"], "done");
    assert_eq!(recovered["round"], 2);
    assert_eq!(recovered["cadence"], json!({"kind":"once"}));
    assert!(recovered["settled_at"].is_string());
    assert_eq!(
        loop_rounds(&history(&mut client, &session).await).len(),
        delivered
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    // A pre-existing terminal outcome keeps its reason and original retention
    // even when lookup discovers an accepted handover.
    record["state"] = json!("stopped");
    record["settled_at"] = record["expires_at"].clone();
    record["stopped_reason"] = json!("branch_ended");
    write_loop_file(home.path(), &json!({"version":1,"loops":[record]}));
    let _server = start(home.path(), Arc::new(Script::default())).await;
    wait_for("the terminal record's handover to settle", || {
        stored_loops(home.path())[0]["delivering_round"].is_null()
    })
    .await;
    let terminal = &stored_loops(home.path())[0];
    assert_eq!(terminal["state"], "stopped");
    assert_eq!(terminal["settled_at"], record["settled_at"]);
    assert_eq!(terminal["stopped_reason"], record["stopped_reason"]);
    assert_eq!(terminal["last_input_id"], recovered["last_input_id"]);
    assert_eq!(terminal["round"], 2);
}

/// A restart whose one startup lookup answers nothing settles the round on the
/// timer's next pass, not a minute later: while the round is unsettled the
/// loop writes nothing, so a minute of waiting is a minute without a round.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_retries_an_unanswered_lookup_on_the_next_tick() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;

    client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": "watch"}),
        )
        .await
        .unwrap();
    wait_for("round 1", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["round"] == json!(2))
    })
    .await;
    let delivered = loop_rounds(&history(&mut client, &session).await).len();
    assert_eq!(delivered, 1);

    // The state a crash between the input write and the settle leaves.
    edit_loops(home.path(), |loops| {
        loops[0]["round"] = json!(1);
        loops[0]["delivering_round"] = json!(1);
        loops[0]["state"] = json!("running");
        loops[0]["next_at"] = Value::Null;
        loops[0]["last_round_at"] = Value::Null;
    });
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let lookups = dim_agent_scheduler::testing::signals(home.path()).loop_lookups();
    let mut recovery = None;
    let server = start_armed(home.path(), Arc::new(Script::default()), |holds| {
        holds.fail_lookups(usize::MAX);
        recovery = Some(holds.clone());
    })
    .await;
    let mut client = connect(&server).await;
    dim_agent_scheduler::testing::loop_lookup(home.path(), lookups).await;

    let owner = server.service::<dim_agent_scheduler::Loops>().unwrap();
    let id = stored_loops(home.path())[0]["loop_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let schedule: dim_agent_scheduler::Schedule =
        serde_json::from_value(json!({"every_minutes":5})).unwrap();
    let error = owner
        .update(
            &session,
            "main",
            &id,
            Some(schedule.clone()),
            Some("future".into()),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "service_reloading");
    assert_eq!(stored_loops(home.path())[0]["prompt"], "watch");
    recovery.unwrap().fail_lookups(0);

    // The startup pass's lookup was lost, so the round stays `delivering` and
    // the per-tick pass asks again. One crossed tick is that retry — far short
    // of the minute a one-shot startup pass would leave it unsettled for — and
    // the record is read once after it.
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    assert!(
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["delivering_round"].is_null()),
        "the per-tick pass settles the round after the unanswered startup lookup"
    );

    let changed = owner
        .update(&session, "main", &id, Some(schedule), Some("future".into()))
        .await
        .unwrap();
    assert_eq!(changed.prompt, "future");
    let after = loop_rounds(&history(&mut client, &session).await).len();
    assert_eq!(
        after, delivered,
        "the accepted round is settled by lookup; nothing is written again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn migration_preserves_fixed_windows_and_terminal_retention() {
    let home = home();
    let clock = dim_agent_scheduler::testing::clock(home.path());
    let now = clock.now();
    let stamp = |at: jiff::Timestamp| at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let due = stamp(now + jiff::SignedDuration::from_hours(2));
    let created = stamp(now - jiff::SignedDuration::from_hours(24));
    let base = json!({"loop_id":"fixed","session_id":"s","branch_id":"b","prompt":"check",
        "state":"running","round":3,"created_at":created,"expires_at":stamp(now + jiff::SignedDuration::from_hours(144)),
        "next_at":due,"last_input_id":"queued","last_round_at":created,
        "cadence":{"kind":"every","every_seconds":120,"anchor":created}});
    let mut once = base.clone();
    once["loop_id"] = json!("once");
    once["cadence"] = json!({"kind":"self_paced"});
    let mut waiting = once.clone();
    waiting["loop_id"] = json!("waiting");
    waiting["state"] = json!("waiting");
    waiting.as_object_mut().unwrap().remove("next_at");
    let mut stopped = waiting.clone();
    stopped["loop_id"] = json!("stopped");
    stopped["state"] = json!("stopped");
    stopped["settled_at"] = json!(created);
    stopped["stopped_reason"] = json!("branch_missing");
    let mut expired = stopped.clone();
    expired["loop_id"] = json!("expired");
    expired["state"] = json!("expired");
    expired.as_object_mut().unwrap().remove("stopped_reason");
    write_loop_file(
        home.path(),
        &json!({"version":1,"loops":[base,once,waiting,stopped,expired]}),
    );
    let server = start(home.path(), Arc::new(Script::default())).await;
    let file = std::fs::read(home.path().join("scheduler/loops.json")).unwrap();
    let envelope: Value = serde_json::from_slice(&file).unwrap();
    assert_eq!(envelope["version"], 1);
    let document: Value = serde_json::from_str(envelope["text"].as_str().unwrap()).unwrap();
    assert_eq!(document["version"], 2);
    let rows = document["loops"].as_array().unwrap();
    assert_eq!(rows[0], base);
    once["cadence"] = json!({"kind":"once"});
    assert_eq!(rows[1], once);
    assert_eq!(rows[2]["state"], "stopped");
    assert_eq!(rows[2]["stopped_reason"], "self_paced_retired");
    assert!(rows[2]["settled_at"].is_string());
    assert!(rows[2]["next_at"].is_null());
    for (index, mut old) in [(3, stopped), (4, expired)] {
        old["cadence"] = json!({"kind":"once"});
        assert_eq!(rows[index], old);
    }
    let owner = server.service::<dim_agent_scheduler::Loops>().unwrap();
    for id in ["fixed", "once"] {
        owner.stop("s", id).await.unwrap();
    }
    clock.advance(jiff::SignedDuration::from_hours(144));
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    let retained = stored_loops(home.path());
    assert_eq!(retained.len(), 3);
    clock.advance(jiff::SignedDuration::from_hours(25));
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    assert!(stored_loops(home.path()).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_v1_and_unknown_versions_preserve_the_original_file() {
    let valid = json!({"loop_id":"one","session_id":"s","branch_id":"main","prompt":"old", "cadence":{"kind":"self_paced"},"state":"waiting","round":2,
        "created_at":"2025-05-01T00:00:00.000Z","expires_at":"2025-05-08T00:00:00.000Z"});
    for text in [
        json!({"version":1,"loops":[valid,{"loop_id":"bad","state":"waiting"}]}).to_string(),
        json!({"version":1,"loops":[valid,valid]}).to_string(),
        json!({"version":3,"loops":[]}).to_string(),
        "{\"version\":1,\"loops\":[".to_owned(),
    ] {
        let home = home();
        let path = home.path().join("scheduler/loops.json");
        let original = serde_json::to_vec(&json!({"version":1,"text":text})).unwrap();
        std::fs::write(&path, &original).unwrap();
        let server = start(home.path(), Arc::new(Script::default())).await;
        assert!(server.service::<dim_agent_scheduler::Loops>().is_none());
        assert_eq!(std::fs::read(path).unwrap(), original);
        server.shutdown();
        server.join().await.unwrap();
    }
}

/// `session.loop.list` answers on a cold Session: Rpc restores it for the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_works_on_a_cold_session() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;

    client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": "cold"}),
        )
        .await
        .unwrap();
    client
        .rpc(
            "session.idle",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await
        .unwrap();

    let listed: Value = client
        .rpc("session.loop.list", json!({"sessionId": session}))
        .await
        .unwrap();
    assert_eq!(
        listed["loops"].as_array().map(Vec::len),
        Some(1),
        "the read restores the Session and answers"
    );
}

/// A fixed loop's window is skipped while the round it delivered is still
/// pending: the skip writes nothing, and releasing the branch delivers the next
/// round at the following window.
///
/// `input/consumed` is written when a turn consumes an input
/// (`crates/dim-agent-capabilities/src/input_queue.rs:86-96`), so a held model
/// request does not by itself keep the round pending — the round's turn has
/// started and consumed it. The branch is therefore held by a *first* plain
/// Queue input, which the loop's round queues behind and which stays pending
/// until the hold is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fixed_loop_skips_a_window_while_its_round_is_pending() {
    let home = home();
    let model = Arc::new(Script::default());
    model.hold("busy-marker");
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;

    // The first input's turn is held inside the model request, so the branch
    // is busy and the loop's round waits behind it, applied but unconsumed.
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "busy-marker"}),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if model.count() >= 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the first turn's request is held");

    client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": "poll the build", "everySeconds": 60}),
        )
        .await
        .unwrap();
    wait_for("round one to be delivered", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["last_input_id"].is_string())
    })
    .await;
    let rounds = loop_rounds(&history(&mut client, &session).await).len();
    assert_eq!(rounds, 1, "round one is delivered");

    let clock = dim_agent_scheduler::testing::clock(home.path());
    let first = &stored_loops(home.path())[0];
    let due: jiff::Timestamp = first["next_at"].as_str().unwrap().parse().unwrap();
    clock.advance_to(due);
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    let next: jiff::Timestamp = stored_loops(home.path())[0]["next_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(next.duration_since(due).as_secs(), 60);
    assert_eq!(
        loop_rounds(&history(&mut client, &session).await).len(),
        rounds,
        "a skipped window writes nothing"
    );

    // A wake after many missed windows delivers once, then follows the original anchor.
    model.release();
    wait_consumed(&mut client, &session, &first["last_input_id"]).await;
    let wake = next + jiff::SignedDuration::from_secs(101 * 60 + 10);
    clock.advance_to(wake);
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    let record = &stored_loops(home.path())[0];
    assert_eq!(record["round"], 3);
    let after: jiff::Timestamp = record["next_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(after.duration_since(next).as_secs(), 102 * 60);
    assert_eq!(
        loop_rounds(&history(&mut client, &session).await).len(),
        2,
        "round two is the second delivery"
    );
}

/// An update waiting for a handover applies after the delivery settles.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_waits_for_the_pass_and_keeps_its_deadline() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;

    let loops = server.service::<dim_agent_scheduler::Loops>().unwrap();
    let created = loops
        .start(dim_agent_scheduler::StartRequest {
            session_id: session.clone(),
            branch_id: "main".into(),
            prompt: "watch the deploy".into(),
            schedule: serde_json::from_value(json!({"every_minutes":60})).unwrap(),
            immediate: false,
        })
        .await
        .unwrap();
    let loop_id = created.loop_id;
    let clock = dim_agent_scheduler::testing::clock(home.path());

    // The connection is held before the clock moves, so the woken pass cannot
    // finish its input write before the hold exists.
    let lock = rusqlite::Connection::open(home.path().join("dimcode.sqlite")).unwrap();
    lock.busy_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    clock.advance(jiff::SignedDuration::from_secs(3610));

    // The pass marks the round delivering, then waits on the held connection
    // while it holds the loop lock.
    wait_for("the pass to reach its input write", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["delivering_round"] == json!(1))
    })
    .await;

    let before = dim_agent_scheduler::testing::clock(home.path()).now();
    let schedule = serde_json::from_value(json!({"every_minutes":10})).unwrap();
    let mut arming = Box::pin(loops.update(&session, "main", &loop_id, Some(schedule), None));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut arming)
            .await
            .is_err(),
        "the update waits for the pass's loop lock"
    );

    lock.execute_batch("COMMIT").unwrap();
    drop(lock);
    let armed = arming.await.unwrap();
    assert_eq!(armed.state.name(), "running", "{armed:?}");

    let record = &stored_loops(home.path())[0];
    assert_eq!(record["state"], json!("running"), "{record}");
    let at = record["next_at"]
        .as_str()
        .expect("an armed deadline")
        .parse::<jiff::Timestamp>()
        .unwrap();
    let delta = at.duration_since(before).as_secs();
    assert!(
        (590..=610).contains(&delta),
        "the update scheduled a ten-minute interval, got {delta}"
    );
}

/// A `start` that races a pass expiring the line's last live loop waits for it,
/// so its record write and its live-loop refresh land after the pass settled:
/// the flag stores the file no later write supersedes, and the new loop's round
/// 1 goes out on the next pass instead of waiting for another mutation.
///
/// An expiry writes no input, so the pass is held at the input write of a
/// second Session's due loop in the same snapshot: it has read the snapshot,
/// holds the loop lock and has the expiry change uncommitted while it waits on
/// the held store connection. That is the seam
/// `an_update_waits_for_the_pass_and_keeps_its_deadline` uses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_racing_an_expiry_pass_waits_and_delivers_round_one() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;
    let other = create_session(&mut client, home.path(), &[], true).await;

    let created: Value = client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": "old"}),
        )
        .await
        .unwrap();
    let old = created["loop"]["loopId"].as_str().unwrap().to_owned();
    wait_for("the first loop's first round", || {
        stored_loops(home.path())
            .iter()
            .any(|record| record["loop_id"] == json!(old) && record["round"] == json!(2))
    })
    .await;

    client
        .rpc(
            "session.loop.start",
            json!({"sessionId": other, "prompt": "other", "schedule":{"after_minutes":60}}),
        )
        .await
        .unwrap();
    // Expiry and the other Session's first handover fall in the same pass.
    let clock = dim_agent_scheduler::testing::clock(home.path());
    let past = (clock.now() - jiff::SignedDuration::from_secs(5))
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    edit_loops(home.path(), |loops| {
        let record = loops
            .iter_mut()
            .find(|record| record["loop_id"] == old)
            .unwrap();
        record["expires_at"] = json!(past);
    });

    // The connection is held before the clock moves, so the woken pass cannot
    // finish its input write before the hold exists.
    let lock = rusqlite::Connection::open(home.path().join("dimcode.sqlite")).unwrap();
    lock.busy_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    clock.advance(jiff::SignedDuration::from_secs(3610));

    // The pass has read the snapshot with the loop lock taken, marked the
    // second loop's round delivering, and waits on the held connection with
    // the expiry change still uncommitted.
    wait_for("the pass to reach its input write", || {
        stored_loops(home.path()).iter().any(|record| {
            record["session_id"] == json!(other) && record["delivering_round"] == json!(1)
        })
    })
    .await;

    let id = client
        .send(
            "session.loop.start",
            json!({"sessionId": session, "branchId": "main", "prompt": "new"}),
        )
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), client.response(id))
            .await
            .is_err(),
        "the start waits for the pass's loop lock"
    );

    lock.execute_batch("COMMIT").unwrap();
    drop(lock);
    let started: Value = client.response(id).await.unwrap();
    let started = &started["loop"];
    assert_eq!(started["state"], json!("running"), "{started}");
    let new_id = started["loopId"].as_str().unwrap().to_owned();

    let records = stored_loops(home.path());
    assert!(
        records
            .iter()
            .any(|record| record["loop_id"] == json!(old) && record["state"] == json!("expired")),
        "the pass settled the expired loop: {records:?}"
    );
    assert!(
        records
            .iter()
            .any(|record| record["loop_id"] == json!(new_id)),
        "the start stored its record after the settle: {records:?}"
    );

    // The refresh left the flag true, so the next pass delivers the new loop's
    // round 1 rather than taking the early return.
    let marker =
        format!("<dim-scheduler kind=\"loop\" loop=\"{new_id}\" round=\"1\"></dim-scheduler>");
    wait_for("the new loop's round 1", || {
        stored_loops(home.path())
            .iter()
            .any(|record| record["loop_id"] == json!(new_id) && record["round"] == json!(2))
    })
    .await;
    let rounds = loop_rounds(&history(&mut client, &session).await);
    assert!(
        rounds.iter().any(|event| marker_of(event) == marker),
        "the next pass delivered the new loop's round 1: {rounds:?}"
    );
}

/// A loop started without `branchId` reaches the line the Session's
/// conversation is on, and its rounds are delivered there, not on the root
/// (timeline branches §20.22).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_loop_started_without_a_branch_follows_the_default_branch() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &["branch"], true).await;
    let agent = server.agent().expect("the default Agent");
    let at = agent
        .get_session(&session)
        .unwrap()
        .sequence("main")
        .unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": session, "parentBranchId": "main", "at": at,
                "prompt": "Child work."}),
        )
        .await
        .unwrap()["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    client
        .rpc(
            "session.branch_set_default",
            json!({"sessionId": session, "branchId": branch}),
        )
        .await
        .unwrap();

    let created: Value = client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": "check the deploy"}),
        )
        .await
        .unwrap();
    let loop_id = created["loop"]["loopId"].as_str().unwrap().to_owned();
    assert_eq!(created["loop"]["state"], "running");
    assert_eq!(created["loop"]["branchId"], json!(branch), "{created}");

    wait_for("round 1 to settle", || {
        stored_loops(home.path())
            .first()
            .is_some_and(|record| record["round"] == json!(2))
    })
    .await;
    let rounds = loop_rounds(&history_on(&mut client, &session, &branch).await);
    assert_eq!(rounds.len(), 1, "the default branch takes the round");
    let marker = marker_of(&rounds[0]);
    assert!(
        marker.contains(&format!("loop=\"{loop_id}\"")) && marker.contains("round=\"1\""),
        "the marker names the loop and its round: {marker}"
    );
    assert!(
        loop_rounds(&history(&mut client, &session).await).is_empty(),
        "the root takes nothing"
    );
}

/// The tool's `start` never delivers at the call: its first round is due after
/// the delay it was given, and its result names that due time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_start_waits_its_delay_and_delivers_one_round() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &["loop"], true).await;

    model.push(vec![ToolCall {
        id: "call-1".into(),
        name: "loop".into(),
        input: json!({"action": "start", "schedule": {"after_minutes":10}, "prompt": "check the deploy"})
            .as_object()
            .cloned()
            .unwrap(),
    }]);
    let before = dim_agent_scheduler::testing::clock(home.path()).now();
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "set the loop"}),
        )
        .await
        .unwrap();

    wait_for("the loop record", || !stored_loops(home.path()).is_empty()).await;
    let record = stored_loops(home.path())[0].clone();
    let due = record["next_at"]
        .as_str()
        .expect("round 1 is due after the delay")
        .parse::<jiff::Timestamp>()
        .unwrap();
    let delay = due.duration_since(before).as_secs();
    assert!(
        (600..=605).contains(&delay),
        "the first round is 600 s after the call, got {delay}: {record}"
    );

    // A pass just before the delay writes nothing.
    let clock = dim_agent_scheduler::testing::clock(home.path());
    clock.advance_to(due - jiff::SignedDuration::from_secs(2));
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    assert!(
        loop_rounds(&history(&mut client, &session).await).is_empty(),
        "nothing is delivered at the call or before the delay"
    );

    // The due time delivers exactly one round.
    clock.advance_to(due);
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        while loop_rounds(&history(&mut client, &session).await).is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("round 1 is delivered at the due time");
    let rounds = loop_rounds(&history(&mut client, &session).await);
    assert_eq!(rounds.len(), 1, "exactly one round is delivered");
    assert!(
        marker_of(&rounds[0]).contains("round=\"1\""),
        "the round is round 1: {}",
        marker_of(&rounds[0])
    );

    wait_for("the tool result", || model.tool_result("call-1").is_some()).await;
    let (text, is_error) = model.tool_result("call-1").unwrap();
    assert!(!is_error, "{text}");
    let stamp = due.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    assert!(
        text.contains(&stamp),
        "the result names the due time {stamp}: {text}"
    );
    assert!(text.contains("once"), "{text}");
    wait_for("the one-shot to settle", || {
        stored_loops(home.path())[0]["state"] == "done"
    })
    .await;
    clock.advance(jiff::SignedDuration::from_secs(3600));
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    assert_eq!(loop_rounds(&history(&mut client, &session).await).len(), 1);
}

/// A tool start requires a schedule.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_start_without_a_schedule_is_refused_and_writes_nothing() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &["loop"], true).await;

    model.push(vec![ToolCall {
        id: "call-1".into(),
        name: "loop".into(),
        input: json!({"action": "start", "prompt": "check the deploy"})
            .as_object()
            .cloned()
            .unwrap(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "set the loop"}),
        )
        .await
        .unwrap();

    wait_for("the tool result", || model.tool_result("call-1").is_some()).await;
    let (text, is_error) = model.tool_result("call-1").unwrap();
    assert!(is_error, "{text}");
    assert!(text.contains("loop_invalid"), "{text}");
    assert!(text.contains("schedule"), "{text}");
    assert!(
        stored_loops(home.path()).is_empty(),
        "a refused start writes no record"
    );
    assert!(loop_rounds(&history(&mut client, &session).await).is_empty());
}

/// A schedule edit before the first round replaces its due time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_before_the_first_round_replaces_its_due_time() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &["loop"], true).await;

    model.push(vec![ToolCall {
        id: "call-1".into(),
        name: "loop".into(),
        input: json!({"action": "start", "schedule": {"after_minutes":10}, "prompt": "check the deploy"})
            .as_object()
            .cloned()
            .unwrap(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "set the loop"}),
        )
        .await
        .unwrap();
    wait_for("the loop record", || !stored_loops(home.path()).is_empty()).await;
    let first = stored_loops(home.path())[0]["next_at"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();

    model.push(vec![ToolCall {
        id: "call-2".into(),
        name: "loop".into(),
        input: json!({"action": "update", "loop_id":stored_loops(home.path())[0]["loop_id"], "schedule":{"after_minutes":2}})
            .as_object()
            .cloned()
            .unwrap(),
    }]);
    let armed = dim_agent_scheduler::testing::clock(home.path()).now();
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "run it sooner"}),
        )
        .await
        .unwrap();

    wait_for("the replaced due time", || {
        stored_loops(home.path()).first().is_some_and(|record| {
            record["next_at"]
                .as_str()
                .is_some_and(|at| at.parse::<jiff::Timestamp>().ok() != Some(first))
        })
    })
    .await;
    let record = stored_loops(home.path())[0].clone();
    let due = record["next_at"]
        .as_str()
        .expect("the armed round is due")
        .parse::<jiff::Timestamp>()
        .unwrap();
    let delay = due.duration_since(armed).as_secs();
    assert!(
        (120..=125).contains(&delay),
        "the update replaces the due time with a two-minute delay, got {delay}: {record}"
    );
    assert!(due < first, "the pending 600 s round is replaced: {record}");

    let clock = dim_agent_scheduler::testing::clock(home.path());
    clock.advance_to(due - jiff::SignedDuration::from_secs(2));
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    assert!(
        loop_rounds(&history(&mut client, &session).await).is_empty(),
        "nothing is delivered before the replaced due time"
    );
    clock.advance_to(due);
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        while loop_rounds(&history(&mut client, &session).await).is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("round 1 is delivered at the replaced due time");
    assert_eq!(
        loop_rounds(&history(&mut client, &session).await).len(),
        1,
        "one round is delivered"
    );
}

/// A model recurrence waits a full interval and survives restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_recurrence_keeps_its_round_across_a_restart() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &["loop"], true).await;

    model.push(vec![ToolCall {
        id: "call-1".into(),
        name: "loop".into(),
        input: json!({"action": "start", "schedule": {"every_minutes":10}, "prompt": "check the deploy"})
            .as_object()
            .cloned()
            .unwrap(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "set the loop"}),
        )
        .await
        .unwrap();
    wait_for("the loop record", || !stored_loops(home.path()).is_empty()).await;
    let first = stored_loops(home.path())[0].clone();
    let due = first["next_at"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();
    let anchor = first["cadence"]["anchor"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();
    assert_eq!(due.duration_since(anchor).as_secs(), 600);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let clock = dim_agent_scheduler::testing::clock(home.path());

    clock.advance_to(due - jiff::SignedDuration::from_secs(2));
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    assert!(
        loop_rounds(&history(&mut client, &session).await).is_empty(),
        "a restart before the delay does not fire the round"
    );

    clock.advance_to(due);
    dim_agent_scheduler::testing::step(home.path(), 1).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        while loop_rounds(&history(&mut client, &session).await).is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the restored round is delivered at its due time");
    wait_for("the next automatic window", || {
        stored_loops(home.path())[0]["round"] == 2
    })
    .await;
    let after = stored_loops(home.path())[0]["next_at"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();
    assert_eq!(after.duration_since(due).as_secs(), 600);
    assert_eq!(
        loop_rounds(&history(&mut client, &session).await).len(),
        1,
        "the round is delivered once"
    );
}

/// Session methods bound their preview while the stored delivery text stays complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_bounds_the_prompt_preview() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &[], true).await;
    let prompt = format!("first line\n{}", "p".repeat(8_000));

    let created: Value = client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "prompt": prompt}),
        )
        .await
        .unwrap();
    assert_eq!(created["loop"]["prompt"], &prompt[..4096]);
    assert_eq!(created["loop"]["prompt_truncated"], true);
    assert_eq!(stored_loops(home.path())[0]["prompt"], prompt);

    let listed: Value = client
        .rpc("session.loop.list", json!({"sessionId": session}))
        .await
        .unwrap();
    let records = listed["loops"].as_array().unwrap();
    assert_eq!(records.len(), 1, "{listed}");
    assert_eq!(records[0]["prompt"], &prompt[..4096], "{listed}");
}

/// Model start and update results bound their prompt previews.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_replies_bound_the_loop_prompt() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &["loop"], true).await;
    let prompt = "x".repeat(5_000);
    let preview = "x".repeat(4_096);

    let check = |id: &str| {
        let (text, is_error) = model.tool_result(id).expect("the tool replied");
        assert!(!is_error, "{text}");
        assert!(text.contains("\"prompt_truncated\":true"), "{text}");
        assert!(
            !text.contains(&prompt),
            "the whole prompt is not repeated: {text}"
        );
        assert!(
            text.contains(&preview),
            "the preview keeps the first 4 KiB: {text}"
        );
    };

    model.push(vec![ToolCall {
        id: "call-1".into(),
        name: "loop".into(),
        input: json!({"action":"start","schedule":{"after_minutes":10},"prompt":prompt})
            .as_object()
            .cloned()
            .unwrap(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "set the loop"}),
        )
        .await
        .unwrap();
    wait_for("the start result", || model.tool_result("call-1").is_some()).await;
    check("call-1");
    let loop_id = stored_loops(home.path())[0]["loop_id"].clone();

    model.push(vec![ToolCall {
        id: "call-2".into(),
        name: "loop".into(),
        input: json!({"action":"update","loop_id":loop_id,"schedule":{"after_minutes":2}})
            .as_object()
            .cloned()
            .unwrap(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "run it sooner"}),
        )
        .await
        .unwrap();
    wait_for("the update result", || {
        model.tool_result("call-2").is_some()
    })
    .await;
    check("call-2");

    model.push(vec![ToolCall {
        id: "call-3".into(),
        name: "loop".into(),
        input: json!({"action":"stop","loop_id":loop_id})
            .as_object()
            .cloned()
            .unwrap(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "stop it"}),
        )
        .await
        .unwrap();
    wait_for("the stop result", || model.tool_result("call-3").is_some()).await;
    let (text, is_error) = model.tool_result("call-3").unwrap();
    assert!(!is_error, "{text}");
    assert!(text.contains(loop_id.as_str().unwrap()), "{text}");
}

/// A sibling task is hidden from lists and edits. Its stop receipt exposes only identity and timing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_reply_carries_the_prompt_of_the_calling_branch_only() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), &["loop", "branch"], true).await;

    // The child's opening turn waits at the model, so the child's first round
    // stays queued and the batches below reach the turn on `main`.
    model.hold("Child work.");
    let agent = server.agent().expect("the default Agent");
    let at = agent
        .get_session(&session)
        .unwrap()
        .sequence("main")
        .unwrap();
    let child = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": session, "parentBranchId": "main", "at": at,
                "prompt": "Child work."}),
        )
        .await
        .unwrap()["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let foreign_prompt = "inspect the child branch";
    let foreign: Value = client
        .rpc(
            "session.loop.start",
            json!({"sessionId": session, "branchId": child, "prompt": foreign_prompt}),
        )
        .await
        .unwrap();
    let foreign_id = foreign["loop"]["loopId"].as_str().unwrap().to_owned();

    let own_prompt = "inspect the main branch";
    let own = client.rpc("session.loop.start", json!({"sessionId":session,"branchId":"main", "prompt":own_prompt,"schedule":{"after_minutes":10}})).await.unwrap();
    let own_id = own["loop"]["loopId"].as_str().unwrap();
    for (id, input) in [
        (
            "call-1",
            json!({"action": "update", "loop_id": foreign_id, "prompt":"changed"}),
        ),
        ("call-2", json!({"action": "stop", "loop_id": foreign_id})),
        (
            "call-3",
            json!({"action": "update", "loop_id":own_id, "schedule":{"every_minutes":10}}),
        ),
        ("call-4", json!({"action": "list"})),
    ] {
        model.push(vec![ToolCall {
            id: id.into(),
            name: "loop".into(),
            input: input.as_object().cloned().unwrap(),
        }]);
    }

    client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"branchId":"main","text":"manage the checks"}),
        )
        .await
        .unwrap();
    wait_for("the loop tool results", || {
        (1..=4).all(|n| model.tool_result(&format!("call-{n}")).is_some())
    })
    .await;

    let reply = |id: &str| {
        let (text, is_error) = model.tool_result(id).expect("the tool replied");
        assert!(!is_error, "{text}");
        text
    };
    let (error, refused) = model.tool_result("call-1").unwrap();
    assert!(refused && !error.contains(foreign_prompt), "{error}");
    let stopped = reply("call-2");
    assert!(
        stopped.contains(&foreign_id) && !stopped.contains("prompt"),
        "{stopped}"
    );
    assert!(reply("call-3").contains(own_prompt));
    let listed = reply("call-4");
    assert!(
        !listed.contains(foreign_prompt) && !listed.contains(&foreign_id),
        "list names no loop of another branch: {listed}"
    );
    assert!(
        listed.contains(own_id) && !listed.contains(own_prompt),
        "list names the calling branch's loop and omits prompts: {listed}"
    );
    model.release();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
