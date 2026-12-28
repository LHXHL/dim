use super::collaboration::GateTools;
use super::deletion::Store;
use super::*;
use dim_agent_capabilities::host::{
    HostError, ModelChunk, ModelConnection, ModelDriver, ModelStopReason, ModelStream,
};
use dim_agent_runtime::testing::branch_events;
use dim_agent_types::{AgentEvent, EventKind, MessageContent, MessagePart, ModelRequest, Role};

const THREAD_REF_FEATURE: &str = "session.submit.threadRef";
const REPLACE_FEATURE: &str = dim_app_server::protocol::BRANCH_REPLACE_FEATURE;

async fn created_session(
    server: &RunningServer,
    agent: &dim_agent_runtime::Agent,
    version: u32,
    tools: Value,
) -> (Client, String, dim_agent_runtime::Session) {
    let mut client = Client::new_version(server, false, version).await;
    let mut options = create_with_branch();
    options["tools"] = tools;
    let created = client.rpc("session.create", options).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    (client, id, session)
}

fn create_with_branch() -> Value {
    json!({
        "cwd": std::env::temp_dir(),
        "tools": ["branch", "wait"],
        "permissionPolicy": {"preset": "full-access"}
    })
}

async fn submit(client: &mut Client, session: &str, branch: &str, text: &str) -> u64 {
    let reply = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": branch, "text": text}),
        )
        .await;
    assert_ok(&reply);
    reply["result"]["event"]["sequence"].as_u64().unwrap()
}

async fn directory(client: &mut Client, session: &str) -> Value {
    let reply = client
        .rpc("session.branches", json!({"sessionId": session}))
        .await;
    assert_ok(&reply);
    reply["result"].clone()
}

async fn branch_ids(client: &mut Client, session: &str) -> Vec<String> {
    let mut ids: Vec<String> = directory(client, session).await["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| branch["branchId"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

async fn history(client: &mut Client, session: &str, branch: &str) -> Value {
    let reply = client
        .rpc(
            "session.history",
            json!({"sessionId": session, "branchId": branch, "after": 0, "limit": 256}),
        )
        .await;
    assert_ok(&reply);
    reply["result"].clone()
}

fn events_of(value: &Value) -> Vec<Value> {
    value["events"].as_array().unwrap().clone()
}

fn carries(events: &[Value], needle: &str) -> bool {
    events
        .iter()
        .any(|event| event.to_string().contains(needle))
}

fn sent_text(request: &ModelRequest) -> String {
    request
        .messages
        .iter()
        .map(|message| message_text(message))
        .collect::<Vec<_>>()
        .join("\n")
}

fn has_image(request: &ModelRequest) -> bool {
    request.messages.iter().any(|message| {
        matches!(&message.content, MessageContent::Parts(parts)
            if parts.iter().any(|part| matches!(part, MessagePart::Image { .. })))
    })
}

async fn wait_branch_text_after(
    session: &dim_agent_runtime::Session,
    branch: &str,
    after: u64,
    needle: &str,
) {
    settled("the line carried the expected block", async {
        loop {
            let events = branch_events(session, branch, ..).await.unwrap();
            let found = events.iter().any(|event| {
                event.sequence > after
                    && matches!(&event.kind, EventKind::InputMessage(data) if data.blocks.iter().any(|block| matches!(block, dim_agent_types::InputBlock::Raw { text, .. } if text.contains(needle))))
            });
            if found {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

async fn wait_delivered_count(session: &dim_agent_runtime::Session, branch: &str, at_least: usize) {
    settled("the line carries the expected deliveries", async {
        loop {
            let events = branch_events(session, branch, ..).await.unwrap();
            let delivered = events
                .iter()
                .filter(|event| matches!(event.kind, EventKind::CollaborationDelivered(_)))
                .count();
            if delivered >= at_least {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

async fn wait_branch_text(session: &dim_agent_runtime::Session, branch: &str, needle: &str) {
    settled("the line carried the expected block", async {
        loop {
            let events = branch_events(session, branch, ..).await.unwrap();
            let found = events.iter().any(|event| match &event.kind {
                EventKind::InputMessage(data) => data
                    .blocks
                    .iter()
                    .any(|block| matches!(block, dim_agent_types::InputBlock::Raw { text, .. } if text.contains(needle))),
                _ => false,
            });
            if found {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

async fn published(session: &dim_agent_runtime::Session, branch: &str, sequence: u64) {
    settled("the appended event is published", async {
        loop {
            if session.line(branch).unwrap().sequence() >= sequence {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

async fn request_after(
    session: &dim_agent_runtime::Session,
    branch: &str,
    after: u64,
) -> Arc<ModelRequest> {
    settled("the line made a new model request", async {
        loop {
            let events = branch_events(session, branch, ..).await.unwrap();
            if let Some(request) = events.iter().rev().find_map(|event| match &event.kind {
                EventKind::ModelCall(data) if event.sequence > after => Some(data.request.clone()),
                _ => None,
            }) {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

async fn last_request(session: &dim_agent_runtime::Session, branch: &str) -> Arc<ModelRequest> {
    settled("the line made a model request", async {
        loop {
            let events = branch_events(session, branch, ..).await.unwrap();
            if let Some(request) = events.iter().rev().find_map(|event| match &event.kind {
                EventKind::ModelCall(data) => Some(data.request.clone()),
                _ => None,
            }) {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

async fn branch_notes(session: &dim_agent_runtime::Session, branch: &str) -> Vec<String> {
    branch_events(session, branch, ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputMessage(data) => Some(data.blocks.clone()),
            _ => None,
        })
        .flatten()
        .filter_map(|block| {
            let dim_agent_types::InputBlock::Raw { text, retire, .. } = block;
            (!retire
                && (text.starts_with("<dim-branch-line") || text.starts_with("<dim-branch-parent")))
            .then_some(text)
        })
        .collect()
}

async fn wait_for_event(
    session: &dim_agent_runtime::Session,
    branch: &str,
    kind: &'static str,
) -> Arc<AgentEvent> {
    settled("the wait finished", async {
        loop {
            let events = branch_events(session, branch, ..).await.unwrap();
            if let Some(event) = events.iter().find(|event| event.kind.key() == kind) {
                return event.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

async fn wait_running(session: &dim_agent_runtime::Session, branch: &str) {
    settled("the line starts its turn", async {
        while !session.state(branch).is_ok_and(|state| state.running) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

async fn wait_tool_page(
    client: &mut Client,
    session: &str,
    branch: &str,
    needle: &str,
) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let page = history(client, session, branch).await;
        let events = events_of(&page);
        if carries(&events, needle) || tokio::time::Instant::now() > deadline {
            return events;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn created_line(client: &mut Client) -> Value {
    settled("the client sees the new line", async {
        loop {
            let notice = client.notice("session.event").await;
            let event = notice["params"]["event"].clone();
            if event["type"] == "branch" && event["name"] == "create" {
                return event;
            }
        }
    })
    .await
}

async fn replacement_is_unchanged(client: &mut Client, session: &str, before: &[String]) {
    let result = directory(client, session).await;
    assert_eq!(result["defaultBranchId"], "main");
    assert_eq!(branch_ids(client, session).await, before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_message_reaches_the_model_with_its_references_and_no_branch_note() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version_offering(&server, false, 4, &[THREAD_REF_FEATURE]).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let referenced = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&referenced);
    let referenced_id = referenced["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();

    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "text": "edited question",
                "references": [{"kind": "session", "sessionId": referenced_id}]
            }),
        )
        .await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(replaced, "main");
    assert_eq!(reply["result"]["defaultBranchId"], replaced);
    assert_eq!(
        reply["result"]["event"]["data"]["user"]["content"][0]["text"],
        "edited question"
    );

    let request = last_request(&session, &replaced).await;
    let text = sent_text(request.as_ref());
    assert!(text.contains("edited question"), "{text}");
    assert!(!text.contains("first question"), "{text}");
    assert!(!text.contains("<dim-branch-line"), "{text}");
    assert!(!text.contains("<dim-branch-parent"), "{text}");
    assert!(
        text.contains("<dim-thread"),
        "the reference block reaches the request: {text}"
    );
    assert!(
        branch_notes(&session, &replaced).await.is_empty(),
        "a replacement line writes no branch note"
    );
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        replaced
    );
    assert!(
        carries(
            &events_of(&history(&mut client, &id, "main").await),
            "first question"
        ),
        "the replaced exchange stays on its line"
    );

    session.idle(&replaced).await.unwrap();
    let cut = submit(&mut client, &id, &replaced, "second thought").await;
    session.idle(&replaced).await.unwrap();
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id,
                "parentBranchId": replaced,
                "at": cut,
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "text": "second edit"
            }),
        )
        .await;
    assert_ok(&reply);
    let second = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(reply["result"]["defaultBranchId"], second);
    let request = last_request(&session, &second).await;
    let text = sent_text(request.as_ref());
    assert!(text.contains("second edit"), "{text}");
    assert!(text.contains("edited question"), "{text}");
    assert!(!text.contains("second thought"), "{text}");
    assert!(!text.contains("<dim-branch-line"), "{text}");
    assert!(
        branch_notes(&session, &second).await.is_empty(),
        "the second replacement writes no branch note"
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_message_reaches_the_model_with_its_images() {
    let home = tempfile::tempdir().unwrap();
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.path().join("state")),
            ..Default::default()
        },
        dim_agent_attachments::install,
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();

    use base64::Engine;
    let image = home.path().join("image.png");
    std::fs::write(
        &image,
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==")
            .unwrap(),
    )
    .unwrap();
    let mut local = Client::new_version(&server, false, 3).await;
    let imported = local
        .rpc(
            "attachment.import",
            json!({"sessionId": id, "path": image, "image": true}),
        )
        .await;
    assert_ok(&imported);

    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "user": {"content": [
                    {"type": "text", "text": "edited question"},
                    {"type": "image", "source": imported["result"]["image"]}
                ]}
            }),
        )
        .await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(reply["result"]["defaultBranchId"], replaced);
    let request = last_request(&session, &replaced).await;
    let text = sent_text(&request);
    assert!(has_image(&request), "{text}");
    assert!(text.contains("edited question"), "{text}");
    assert!(!text.contains("first question"), "{text}");
    assert!(!text.contains("<dim-branch-line"), "{text}");
    assert!(
        branch_notes(&session, &replaced).await.is_empty(),
        "a replacement line writes no branch note"
    );

    session.idle(&replaced).await.unwrap();
    let cut = submit(&mut client, &id, &replaced, "replace this with an image").await;
    session.idle(&replaced).await.unwrap();
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id,
                "parentBranchId": replaced,
                "at": cut,
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "user": {"content": [{"type": "image", "source": imported["result"]["image"]}]}
            }),
        )
        .await;
    assert_ok(&reply);
    let second = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(reply["result"]["defaultBranchId"], second);
    let request = last_request(&session, &second).await;
    let text = sent_text(&request);
    let own = own_input(&session, &second).await;
    assert!(
        own.contains("\"type\":\"image\""),
        "the new line carries its own image: {own}"
    );
    assert!(!text.contains("replace this with an image"), "{text}");
    assert!(text.contains("edited question"), "{text}");
    assert!(!text.contains("<dim-branch-line"), "{text}");
    assert!(
        branch_notes(&session, &second).await.is_empty(),
        "the second replacement writes no branch note"
    );

    drop(client);
    drop(local);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replacement_opens_tool_lines_but_never_reads_or_messages_the_line_it_replaced() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();

    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "text": "edited question"
            }),
        )
        .await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(reply["result"]["defaultBranchId"], replaced);
    wait_for_event(&session, &replaced, "turn/end").await;
    submit(
        &mut client,
        &id,
        &replaced,
        "tool:branch {\"action\":\"create\",\"prompt\":\"child work\"}",
    )
    .await;
    let opened = child_line(&mut client, &id, &replaced).await;
    session.idle(&opened).await.unwrap();
    session.idle(&replaced).await.unwrap();
    let children: Vec<String> = directory(&mut client, &id).await["branches"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|branch| branch["parentBranchId"] == replaced)
        .map(|branch| branch["branchId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        children.len(),
        1,
        "the replacement opens a tool line afterwards: {children:?}"
    );
    session.idle(&children[0]).await.unwrap();
    wait_branch_text(&session, &replaced, "dim-branch-idle").await;

    submit(
        &mut client,
        &id,
        &replaced,
        "tool:branch {\"action\":\"read\",\"branch\":\"main\"}",
    )
    .await;
    let events = wait_tool_page(&mut client, &id, &replaced, "branch_not_kin").await;
    assert!(
        carries(&events, "branch_not_kin"),
        "the replacement cannot read the line it replaced: {}",
        serde_json::to_string(&events).unwrap_or_default()
    );
    assert!(
        !sent_text(last_request(&session, &replaced).await.as_ref()).contains("first question")
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_replacement_leaves_the_conversation_unchanged() {
    let store = Store::new();
    let gate = super::collaboration::GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with_agent(Arc::new(gate.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut options = create_with_branch();
    options["tools"] = json!(["branch", "wait", "hold"]);
    let created = client.rpc("session.create", options).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let before = branch_ids(&mut client, &id).await;

    let future = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first + 40,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_eq!(future["error"]["code"], -32602, "{future}");
    replacement_is_unchanged(&mut client, &id, &before).await;

    let answer = events_of(&history(&mut client, &id, "main").await)
        .iter()
        .find(|event| event["type"] == "step" && event["name"] == "text")
        .map(|event| event["sequence"].as_u64().unwrap())
        .expect("the answer to the first question");
    let assistant = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": answer,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_eq!(assistant["error"]["code"], -32602, "{assistant}");
    replacement_is_unchanged(&mut client, &id, &before).await;

    let image = json!({"type": "image", "source": {"type": "base64", "mediaType": "image/png", "data": "aGVsbG8="}});
    let mut content = vec![json!({"type": "text", "text": "too many images"})];
    for _ in 0..21 {
        content.push(image.clone());
    }
    let images = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "user": {"content": content}
            }),
        )
        .await;
    assert_eq!(images["error"]["code"], -32602, "{images}");
    replacement_is_unchanged(&mut client, &id, &before).await;

    submit(&mut client, &id, "main", "tool:hold {}").await;
    settled("the tool blocks in its gate", async {
        while !gate.entered() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let running = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_eq!(
        running["error"]["data"]["appError"], "branch_replace_unsettled",
        "{running}"
    );
    replacement_is_unchanged(&mut client, &id, &before).await;
    gate.add_permits(1);
    session.idle("main").await.unwrap();

    let started = session
        .line("main")
        .unwrap()
        .timeline()
        .append(
            EventKind::ExecStarted(dim_agent_types::ExecStartedData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                call_id: "call".into(),
                task_id: "task-7".into(),
                description: "sleep 900".into(),
                title: None,
                output_path: String::new(),
                env: None,
            })
            .into(),
        )
        .unwrap();
    published(&session, "main", started.sequence).await;
    let background = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_eq!(
        background["error"]["data"]["appError"], "branch_replace_background",
        "{background}"
    );
    assert!(
        background["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("task-7")),
        "{background}"
    );
    replacement_is_unchanged(&mut client, &id, &before).await;
    let ended = session
        .line("main")
        .unwrap()
        .timeline()
        .append(
            EventKind::ExecEnded(dim_agent_types::ExecEndedData {
                task_id: "task-7".into(),
                status: dim_agent_types::ExecStatus::Cancelled,
                result: dim_agent_types::ToolResult::text("done"),
            })
            .into(),
        )
        .unwrap();
    published(&session, "main", ended.sequence).await;

    let settled = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_ok(&settled);
    let replaced = settled["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(settled["result"]["defaultBranchId"], replaced);
    session.idle(&replaced).await.unwrap();

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_submission_opens_one_line() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": first,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
    });
    let opened = client.rpc("session.branch_replace", request.clone()).await;
    assert_ok(&opened);
    let again = client.rpc("session.branch_replace", request).await;
    assert_ok(&again);
    assert_eq!(opened["result"], again["result"]);
    let lines: Vec<String> = branch_ids(&mut client, &id)
        .await
        .into_iter()
        .filter(|branch| branch != "main")
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(
        opened["result"]["branch"]["branchId"],
        again["result"]["branch"]["branchId"]
    );
    session
        .idle(opened["result"]["branch"]["branchId"].as_str().unwrap())
        .await
        .unwrap();

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_server_keeps_the_replaced_line_without_a_branch_note() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&replaced).await.unwrap();
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    let session = agent.get_session(&id).unwrap();
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        replaced
    );
    assert!(
        branch_notes(&session, &replaced).await.is_empty(),
        "restoring the line writes no branch note"
    );
    let resent = submit(&mut client, &id, &replaced, "after the restart").await;
    let request = request_after(&session, &replaced, resent).await;
    let text = sent_text(&request);
    assert!(text.contains("after the restart"), "{text}");
    assert!(text.contains("edited question"), "{text}");
    assert!(!text.contains("first question"), "{text}");
    assert!(!text.contains("<dim-branch-line"), "{text}");
    assert!(!text.contains("<dim-branch-parent"), "{text}");
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        replaced
    );
    assert!(
        carries(
            &events_of(&history(&mut client, &id, "main").await),
            "first question"
        ),
        "the replaced exchange is still readable"
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_does_not_offer_the_feature_receives_no_replace_member() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut plain = Client::new_version(&server, false, 3).await;
    let mut offering = Client::new_version_offering(&server, false, 3, &[REPLACE_FEATURE]).await;
    let created = plain.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut plain, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let before = session.line("main").unwrap().sequence();
    assert_ok(&plain.rpc("session.attach", json!({"sessionId": id})).await);
    assert_ok(
        &offering
            .rpc("session.attach", json!({"sessionId": id}))
            .await,
    );
    wait_branch_text_after(&session, "main", before, "2 client connections attached").await;
    let reply = plain
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_ok(&reply);
    let rejected = created_line(&mut plain).await;
    assert!(
        rejected["data"].get("replace").is_none(),
        "an older client receives no replace member: {rejected}"
    );
    let accepted = created_line(&mut offering).await;
    assert_eq!(
        accepted["data"]["replace"], true,
        "a client that offers the feature receives the member: {accepted}"
    );

    drop(plain);
    drop(offering);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replacement_on_a_tool_line_retires_the_note_that_no_longer_applies() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    submit(
        &mut client,
        &id,
        "main",
        "tool:branch {\"action\":\"create\",\"prompt\":\"child work\"}",
    )
    .await;
    let child = wait_for_event(&session, "main", "turn/end").await;
    assert!(child.sequence > 0);
    let tool_line = directory(&mut client, &id).await["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|branch| branch["parentBranchId"] == "main")
        .map(|branch| branch["branchId"].as_str().unwrap().to_owned())
        .expect("the tool line the model opened");
    session.idle(&tool_line).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": tool_line}),
            )
            .await,
    );
    let sent = submit(&mut client, &id, &tool_line, "work on the child").await;
    session.idle(&tool_line).await.unwrap();
    let request = last_request(&session, &tool_line).await;
    assert!(
        sent_text(&request).contains("<dim-branch-line"),
        "the tool line carries its own note"
    );

    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": tool_line, "at": sent,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited child work"
            }),
        )
        .await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let request = last_request(&session, &replaced).await;
    let text = sent_text(&request);
    assert!(text.contains("edited child work"), "{text}");
    assert!(!text.contains("work on the child"), "{text}");
    assert!(
        text.contains("no longer applies"),
        "the note the parent left in force is retired: {text}"
    );
    assert!(
        branch_notes(&session, &replaced).await.is_empty(),
        "the replacement writes no note of its own"
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Clone)]
struct CheckGate {
    entered: tokio::sync::watch::Sender<bool>,
    release: tokio::sync::watch::Sender<bool>,
    armed: Arc<std::sync::atomic::AtomicBool>,
    runs: Arc<std::sync::atomic::AtomicUsize>,
}

impl CheckGate {
    fn new() -> Self {
        Self {
            entered: tokio::sync::watch::channel(false).0,
            release: tokio::sync::watch::channel(false).0,
            armed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            runs: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }
    fn arm(&self) {
        self.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    fn holds(&self) -> bool {
        self.armed.swap(false, std::sync::atomic::Ordering::SeqCst)
    }
    fn runs(&self) -> usize {
        self.runs.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn ran(&self) {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    async fn wait_entered(&self) {
        let mut entered = self.entered.subscribe();
        settled(
            "the submit check reaches its gate",
            entered.wait_for(|&entered| entered),
        )
        .await
        .unwrap();
    }
    fn release(&self) {
        self.release.send_replace(true);
    }
    async fn held(&self) {
        self.entered.send_replace(true);
        let mut release = self.release.subscribe();
        release.wait_for(|&released| released).await.unwrap();
    }
}

struct GatedCheck {
    checks: rutis::host::Key<dim_agent_capabilities::agent_loop::input_queue::SubmitChecks>,
    gate: CheckGate,
}

impl rutis::host::DynPlugin for GatedCheck {
    fn name(&self) -> &str {
        "GatedCheck"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.checks.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            use dim_agent_capabilities::agent_loop::input_queue::{SubmitCheckReply, SubmitChecks};
            let checks = ctx.require_at(&self.checks)?;
            let gate = self.gate.clone();
            SubmitChecks::register(&checks, ctx, "gated".into(), move |_, _| {
                let gate = gate.clone();
                Box::pin(async move {
                    gate.ran();
                    if gate.holds() {
                        gate.held().await;
                    }
                    Ok(SubmitCheckReply::Proceed {
                        blocks: Vec::new(),
                        warnings: Vec::new(),
                    })
                })
            })?;
            Ok(rutis::host::Effect::Done)
        })
    }
}

#[derive(Default)]
struct RecordingStore {
    held_cuts: std::sync::Mutex<std::collections::VecDeque<(u64, CheckGate)>>,
    opening_written: std::sync::atomic::AtomicBool,
    opening_lookup: std::sync::Mutex<Option<(String, bool, CheckGate)>>,
    fail_retirement: std::sync::atomic::AtomicBool,
    defer: std::sync::Mutex<Option<String>>,
    holding: std::sync::atomic::AtomicBool,
    held: std::sync::Mutex<
        Vec<(
            dim_agent_runtime::TimelineKey,
            Vec<dim_agent_runtime::StoredEvent>,
            dim_agent_runtime::PublishCallback,
        )>,
    >,
    inner: dim_agent_runtime::MemoryTimelineStore,
    writes: std::sync::Mutex<Vec<(String, Vec<String>)>>,
}

impl RecordingStore {
    fn clear(&self) {
        self.writes.lock().unwrap().clear();
    }
    fn writes(&self) -> Vec<(String, Vec<String>)> {
        self.writes.lock().unwrap().clone()
    }
}

impl dim_agent_runtime::TimelineStore for RecordingStore {
    fn query<'a>(
        &'a self,
        scope: &'a dim_agent_runtime::TimelineReadScope,
        query: &'a dim_agent_runtime::QuerySpec,
        page: Option<&'a dim_agent_runtime::QueryPage>,
    ) -> dim_agent_runtime::BoxFuture<'a, dim_agent_runtime::Result<dim_agent_runtime::QueryResult>>
    {
        use dim_agent_runtime::{QueryFilter, QueryOperand};
        let armed = self.opening_lookup.lock().unwrap().clone();
        if let Some((submission, after_write, gate)) = armed
            && scope.key.branch_id != "main"
            && let Some(QueryFilter::And { conditions }) = &query.filter
            && conditions.iter().any(|item| {
                matches!(item,
                    QueryFilter::Compare {
                        left: QueryOperand::Field { path },
                        right: QueryOperand::Value { value },
                        ..
                    } if path == "data.submission_id" && value.as_str() == Some(submission.as_str())
                )
            })
            && after_write
                == self
                    .opening_written
                    .load(std::sync::atomic::Ordering::SeqCst)
            && self.opening_lookup.lock().unwrap().take().is_some()
        {
            return Box::pin(async move {
                gate.held().await;
                if !after_write {
                    return Err(dim_agent_runtime::AgentError::Storage(
                        "opening lookup failed".into(),
                    ));
                }
                self.inner.query(scope, query, page).await
            });
        }
        if matches!(&query.select, dim_agent_runtime::QuerySelect::Fields { fields }
            if fields.as_slice() == ["data.blocks[].key", "data.blocks[].retire"])
            && self
                .fail_retirement
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Box::pin(async {
                Err(dim_agent_runtime::AgentError::Storage(
                    "retirement read failed".into(),
                ))
            });
        }
        self.inner.query(scope, query, page)
    }
    fn create_session<'a>(
        &'a self,
        session_id: &'a str,
        config: &'a dim_agent_runtime::SessionConfig,
    ) -> dim_agent_runtime::BoxFuture<'a, dim_agent_runtime::Result<()>> {
        self.inner.create_session(session_id, config)
    }
    fn rollback_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> dim_agent_runtime::BoxFuture<'a, dim_agent_runtime::Result<()>> {
        self.inner.rollback_session(session_id)
    }
    fn release_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> dim_agent_runtime::BoxFuture<'a, dim_agent_runtime::Result<()>> {
        self.inner.release_session(session_id)
    }
    fn session_config<'a>(
        &'a self,
        session_id: &'a str,
    ) -> dim_agent_runtime::BoxFuture<
        'a,
        dim_agent_runtime::Result<Option<dim_agent_runtime::SessionConfig>>,
    > {
        self.inner.session_config(session_id)
    }
    fn branches<'a>(
        &'a self,
        session_id: &'a str,
    ) -> dim_agent_runtime::BoxFuture<
        'a,
        dim_agent_runtime::Result<Vec<dim_agent_runtime::StoredBranch>>,
    > {
        self.inner.branches(session_id)
    }
    fn head<'a>(
        &'a self,
        key: &'a dim_agent_runtime::TimelineKey,
    ) -> dim_agent_runtime::BoxFuture<'a, dim_agent_runtime::Result<u64>> {
        self.inner.head(key)
    }
    fn append(
        &self,
        key: dim_agent_runtime::TimelineKey,
        events: Vec<dim_agent_runtime::StoredEvent>,
        publish: dim_agent_runtime::PublishCallback,
    ) -> dim_agent_runtime::Result<()> {
        if let Some((id, _, _)) = self.opening_lookup.lock().unwrap().as_ref()
            && events.iter().any(|event| matches!(&event.event.kind,
                EventKind::InputMessage(data) if data.submission_id.as_deref() == Some(id.as_str())
            ))
        {
            self.opening_written
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if !events.is_empty() {
            let kinds = events
                .iter()
                .map(|stored| stored.event.kind.key().to_string())
                .collect();
            self.writes
                .lock()
                .unwrap()
                .push((key.branch_id.clone(), kinds));
        }
        if let Some(id) = self.defer.lock().unwrap().as_deref() {
            let matching = events.iter().any(|entry| {
                matches!(&entry.event.kind,
                EventKind::InputMessage(data) if data.submission_id.as_deref() == Some(id))
            });
            if matching || self.holding.load(std::sync::atomic::Ordering::SeqCst) {
                self.holding
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                self.held.lock().unwrap().push((key, events, publish));
                return Ok(());
            }
        }
        self.inner.append(key, events, publish)
    }
    fn batch_end<'a>(
        &'a self,
        key: &'a dim_agent_runtime::TimelineKey,
        sequence: u64,
    ) -> dim_agent_runtime::BoxFuture<'a, dim_agent_runtime::Result<()>> {
        if key.branch_id == "main" {
            let mut cuts = self.held_cuts.lock().unwrap();
            if cuts.front().is_some_and(|(cut, _)| *cut == sequence) {
                let (_, gate) = cuts.pop_front().unwrap();
                return Box::pin(async move {
                    self.inner.batch_end(key, sequence).await?;
                    gate.held().await;
                    Ok(())
                });
            }
        }
        self.inner.batch_end(key, sequence)
    }
    fn trace<'a>(
        &'a self,
        key: &'a dim_agent_runtime::TimelineKey,
        sequence: u64,
    ) -> dim_agent_runtime::BoxFuture<
        'a,
        dim_agent_runtime::Result<Option<dim_agent_runtime::TimelineTrace>>,
    > {
        self.inner.trace(key, sequence)
    }
}

fn launch_with_store(
    store: Arc<RecordingStore>,
    extra: impl FnOnce(&mut AgentBuilder),
) -> impl std::future::Future<Output = (RunningServer, dim_agent_runtime::Agent)> {
    launch_with(
        Arc::new(MockTools),
        ServerConfig::default(),
        move |builder| {
            builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store));
            extra(builder);
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replacement_writes_the_default_move_after_the_new_content() {
    let store = Arc::new(RecordingStore::default());
    let (server, agent) = launch_with_store(store.clone(), |_| {}).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    store.clear();

    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&replaced).await.unwrap();

    let writes = store.writes();
    let content = writes
        .iter()
        .position(|(branch, kinds)| {
            branch == &replaced && kinds.iter().any(|kind| kind == "input/message")
        })
        .unwrap_or_else(|| panic!("the replacement writes its content: {writes:?}"));
    let moved = writes
        .iter()
        .position(|(branch, kinds)| {
            branch == "main" && kinds.iter().any(|kind| kind == "branch/default")
        })
        .unwrap_or_else(|| panic!("the replacement moves the default: {writes:?}"));
    assert!(
        content < moved,
        "the new content is written before the default moves, so a crash between them leaves the old conversation as the default: {writes:?}"
    );
    assert!(
        !writes[moved + 1..]
            .iter()
            .any(|(branch, _)| branch == "main"),
        "the default move is the last write to the line, so no later step can leave it pointing at an empty line: {writes:?}"
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_replacement_returns_its_own_line_and_never_moves_the_default_back() {
    let gate = CheckGate::new();
    let (server, agent) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let gate = gate.clone();
        move |builder| {
            builder.require_feature(Feature::new("GatedCheck").session("GatedCheck", {
                let gate = gate.clone();
                move |names| {
                    Ok(Box::new(GatedCheck {
                        checks: names.key()?,
                        gate: gate.clone(),
                    }))
                }
            }));
        }
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let first_submission = uuid::Uuid::new_v4().to_string();
    let first_request = json!({
        "sessionId": id, "parentBranchId": "main", "at": first,
        "submissionId": first_submission, "text": "edited question"
    });
    let opened = client
        .rpc("session.branch_replace", first_request.clone())
        .await;
    assert_ok(&opened);
    let first_line = opened["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&first_line).await.unwrap();
    let second_cut = submit(&mut client, &id, &first_line, "second thought").await;
    session.idle(&first_line).await.unwrap();
    let second = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": first_line, "at": second_cut,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "second edit"
            }),
        )
        .await;
    assert_ok(&second);
    let second_line = second["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(second["result"]["defaultBranchId"], second_line);
    session.idle(&second_line).await.unwrap();

    submit(
        &mut client,
        &id,
        "main",
        "tool:wait {\"millis\":60000,\"text\":\"held\"}",
    )
    .await;
    wait_running(&session, "main").await;

    gate.arm();
    let mut handler = Client::new_version(&server, false, 3).await;
    let replacing =
        tokio::spawn(async move { handler.rpc("session.branch_replace", first_request).await });
    let retried = settled("the retry answers", async {
        tokio::select! {
            reply = replacing => Some(reply.unwrap()),
            _ = gate.wait_entered() => None,
        }
    })
    .await;
    gate.release();
    let retried = retried
        .expect("a completed replacement is answered without running the submit checks again");
    assert_ok(&retried);
    assert_eq!(retried["result"]["branch"]["branchId"], first_line);
    assert_eq!(
        retried["result"]["defaultBranchId"], second_line,
        "a completed replacement is not re-applied: {retried}"
    );
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        second_line,
        "retrying the first edit never moves the default back"
    );
    session.stop("main", "stopped".into()).await.unwrap();
    assert_eq!(branch_ids(&mut client, &id).await.len(), 3);

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_that_moves_after_the_checks_is_checked_again_and_replaced() {
    let gate = CheckGate::new();
    let (server, agent) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let gate = gate.clone();
        move |builder| {
            builder.require_feature(Feature::new("GatedCheck").session("GatedCheck", {
                let gate = gate.clone();
                move |names| {
                    Ok(Box::new(GatedCheck {
                        checks: names.key()?,
                        gate: gate.clone(),
                    }))
                }
            }));
        }
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let before = branch_ids(&mut client, &id).await;
    let checked_before = gate.runs();
    gate.arm();
    let mut handler = Client::new_version(&server, false, 3).await;
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": first,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
    });
    let replacing =
        tokio::spawn(async move { handler.rpc("session.branch_replace", request).await });
    gate.wait_entered().await;
    let extension = dim_agent_types::ExtensionEvent::new(
        "test",
        "noise",
        json!({"written": "while the checks run"}),
    )
    .unwrap();
    let noticed = session
        .line("main")
        .unwrap()
        .timeline()
        .append(dim_agent_types::EventKind::Extension(extension).into())
        .unwrap();
    published(&session, "main", noticed.sequence).await;
    gate.release();
    let reply = settled("the replacement is checked again", replacing)
        .await
        .unwrap();
    assert_ok(&reply);
    let line = reply["result"]["branch"]["branchId"].as_str().unwrap();
    assert_eq!(reply["result"]["defaultBranchId"], line);
    assert_eq!(
        reply["result"]["event"]["data"]["user"]["content"][0]["text"],
        "edited question"
    );
    assert_eq!(
        branch_ids(&mut client, &id).await.len(),
        before.len() + 1,
        "the retry opens one line"
    );
    assert_eq!(
        gate.runs() - checked_before,
        1,
        "the submit checks run once, not once per attempt"
    );
    session.idle(line).await.unwrap();
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_that_changes_during_the_submit_checks_is_not_replaced() {
    let gate = CheckGate::new();
    let (server, agent) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let gate = gate.clone();
        move |builder| {
            builder.require_feature(Feature::new("GatedCheck").session("GatedCheck", {
                let gate = gate.clone();
                move |names| {
                    Ok(Box::new(GatedCheck {
                        checks: names.key()?,
                        gate: gate.clone(),
                    }))
                }
            }));
        }
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let before = branch_ids(&mut client, &id).await;
    gate.arm();
    let mut handler = Client::new_version(&server, false, 3).await;
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": first,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
    });
    let replacing =
        tokio::spawn(async move { handler.rpc("session.branch_replace", request).await });
    gate.wait_entered().await;
    let meanwhile = session
        .line("main")
        .unwrap()
        .timeline()
        .append(
            EventKind::InputMessage(dim_agent_types::InputMessageData::text(
                "meanwhile",
                Some(dim_agent_types::InputMode::Queue),
            ))
            .into(),
        )
        .unwrap();
    published(&session, "main", meanwhile.sequence).await;
    gate.release();
    let refused = replacing.await.unwrap();
    assert_eq!(
        refused["error"]["data"]["appError"], "branch_replace_changed",
        "a new input during the checks still stops the replacement: {refused}"
    );
    replacement_is_unchanged(&mut client, &id, &before).await;
    session.stop("main", "stopped".into()).await.unwrap();

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_client_reads_the_replaced_line_history() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut plain = Client::new_version(&server, false, 3).await;
    let mut offering = Client::new_version_offering(&server, false, 3, &[REPLACE_FEATURE]).await;
    let created = plain.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut plain, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let reply = plain
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_ok(&reply);
    assert_ok(
        &offering
            .rpc("session.attach", json!({"sessionId": id}))
            .await,
    );

    let legacy = events_of(&history(&mut plain, &id, "main").await);
    let create = legacy
        .iter()
        .find(|event| event["type"] == "branch" && event["name"] == "create")
        .expect("the parent records the new line");
    assert!(
        create["data"].get("replace").is_none(),
        "a client without the capability decodes the same fact: {create}"
    );
    let aware = events_of(&history(&mut offering, &id, "main").await);
    let create = aware
        .iter()
        .find(|event| event["type"] == "branch" && event["name"] == "create")
        .expect("the parent records the new line");
    assert_eq!(create["data"]["replace"], true, "{create}");

    drop(offering);
    drop(plain);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_creation_carries_no_replace_member() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut offering = Client::new_version_offering(&server, false, 3, &[REPLACE_FEATURE]).await;
    let created = offering.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    assert_ok(
        &offering
            .rpc("session.attach", json!({"sessionId": id}))
            .await,
    );
    let first = submit(&mut offering, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let side = offering
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": first - 1, "prompt": "separate question"}),
        )
        .await;
    assert_ok(&side);
    let event = created_line(&mut offering).await;
    assert_ne!(
        event["data"]["replace"], true,
        "an ordinary line carries no replacement mark: {event}"
    );

    drop(offering);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replacement_refuses_an_authorization() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let before = branch_ids(&mut client, &id).await;
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question",
                "authorization": {"providerId": "other", "claims": {}, "readOnly": true}
            }),
        )
        .await;
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    replacement_is_unchanged(&mut client, &id, &before).await;

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_delegation_does_not_block_the_replacement() {
    use dim_agent_types::{
        CollaborationDeliveredData, CollaborationDelivery, CollaborationErrorCode,
        CollaborationRequestData, CollaborationTarget,
    };
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let parent = session.line("main").unwrap();
    let request = parent
        .timeline()
        .append(
            EventKind::CollaborationRequest(CollaborationRequestData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                call_id: "call".into(),
                target: CollaborationTarget::Agent {
                    agent_id: "agent-1".into(),
                },
                prompt: "audit the module".into(),
                title: Some("audit".into()),
            })
            .into(),
        )
        .unwrap();
    let failure = parent
        .timeline()
        .append(
            EventKind::CollaborationDelivered(CollaborationDeliveredData {
                op_event_id: request.id.clone(),
                delivery: CollaborationDelivery::Error {
                    error: CollaborationErrorCode::Interrupted,
                },
            })
            .into(),
        )
        .unwrap();
    published(&session, "main", failure.sequence).await;
    drop(parent);
    wait_delivered_count(&session, "main", 2).await;

    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_ok(&reply);
    assert_eq!(
        reply["result"]["defaultBranchId"],
        reply["result"]["branch"]["branchId"]
    );
    session
        .idle(reply["result"]["branch"]["branchId"].as_str().unwrap())
        .await
        .unwrap();

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_after_another_default_choice_leaves_it_alone() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": first,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
    });
    let reply = client.rpc("session.branch_replace", request.clone()).await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&replaced).await.unwrap();

    let side = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": first - 1, "prompt": "separate question"}),
        )
        .await;
    assert_ok(&side);
    let selected = side["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&selected).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": selected}),
            )
            .await,
    );
    let before = branch_ids(&mut client, &id).await;

    let retried = client.rpc("session.branch_replace", request).await;
    assert_ok(&retried);
    assert_eq!(retried["result"]["branch"]["branchId"], replaced);
    assert_eq!(retried["result"]["defaultBranchId"], selected, "{retried}");
    assert_eq!(branch_ids(&mut client, &id).await, before);
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        selected,
        "a retry never moves the default away from a later choice"
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_replacement_never_reports_the_line_it_replaced_to_recall() {
    let store = Store::new();
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        store.config(),
        dim_agent_capabilities::agent_loop::narrative::recall::install,
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut options = create_with_branch();
    options["tools"] = json!(["branch", "wait", "recall"]);
    let created = client.rpc("session.create", options).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "tool:recall {}"
            }),
        )
        .await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_for_event(&session, &replaced, "turn/end").await;
    let events = branch_events(&session, &replaced, ..).await.unwrap();
    let result = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => data.results.first().map(|row| &row.result),
            _ => None,
        })
        .expect("recall returned a result");
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let model_text = serde_json::to_string(&result.content).unwrap();
    assert!(
        !model_text.contains("this line was opened by"),
        "recall keeps the replacement's source out of the model's view: {model_text}"
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_replacement_after_idle_unload_keeps_the_same_line() {
    let store = Store::new();
    let mut config = store.config();
    config.idle_unload_after = Duration::from_secs(1);
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": first,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
    });
    let reply = client.rpc("session.branch_replace", request.clone()).await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&replaced).await.unwrap();
    unloaded(session).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    let session = agent.get_session(&id).unwrap();

    let retried = client.rpc("session.branch_replace", request).await;
    assert_ok(&retried);
    assert_eq!(retried["result"]["branch"]["branchId"], replaced);
    assert_eq!(retried["result"]["defaultBranchId"], replaced);
    submit(&mut client, &id, "main", "post-cut old activity").await;
    session.idle("main").await.unwrap();
    let sent = submit(&mut client, &id, &replaced, "after the unload").await;
    let prompt = request_after(&session, &replaced, sent).await;
    let text = sent_text(prompt.as_ref());
    assert!(text.contains("edited question"), "{text}");
    for marker in [
        "first question",
        "post-cut old activity",
        "<dim-branch-line",
        "<dim-branch-parent",
    ] {
        assert!(!text.contains(marker), "{text}");
    }
    submit(
        &mut client,
        &id,
        &replaced,
        "tool:branch {\"action\":\"message\",\"to\":\"main\",\"content\":\"blocked\"}",
    )
    .await;
    let events = wait_tool_page(&mut client, &id, &replaced, "branch_not_kin").await;
    assert!(carries(&events, "branch_not_kin"), "{events:?}");

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

async fn replace_at(client: &mut Client, id: &str, parent: &str, at: u64, text: &str) -> Value {
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": parent, "at": at,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": text
            }),
        )
        .await;
    assert_ok(&reply);
    reply
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn consecutive_edits_each_become_the_default() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let mut parent = "main".to_owned();
    let mut at = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    for (index, text) in ["edited once", "edited twice", "edited thrice"]
        .into_iter()
        .enumerate()
    {
        let reply = replace_at(&mut client, &id, &parent, at, text).await;
        let line = reply["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            reply["result"]["defaultBranchId"], line,
            "edit {index} takes the default: {reply}"
        );
        session.idle(&line).await.unwrap();
        assert_eq!(
            directory(&mut client, &id).await["defaultBranchId"],
            line,
            "edit {index} stays the default"
        );
        at = submit(&mut client, &id, &line, "follow-up question").await;
        session.idle(&line).await.unwrap();
        parent = line;
    }
    assert_eq!(branch_ids(&mut client, &id).await.len(), 4);

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_of_an_earlier_edit_does_not_move_the_default() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let at = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": at,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited once"
    });
    let first = client.rpc("session.branch_replace", request.clone()).await;
    assert_ok(&first);
    let first_line = first["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&first_line).await.unwrap();
    let follow = submit(&mut client, &id, &first_line, "follow-up question").await;
    session.idle(&first_line).await.unwrap();
    let second = replace_at(&mut client, &id, &first_line, follow, "edited twice").await;
    let second_line = second["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&second_line).await.unwrap();
    let before = branch_ids(&mut client, &id).await;

    let retried = client.rpc("session.branch_replace", request).await;
    assert_ok(&retried);
    assert_eq!(retried["result"]["branch"]["branchId"], first_line);
    assert_eq!(
        retried["result"]["defaultBranchId"], second_line,
        "retrying an earlier edit leaves the later default alone: {retried}"
    );
    assert_eq!(branch_ids(&mut client, &id).await, before);
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        second_line
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_after_switching_back_leaves_the_default() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let at = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": at,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
    });
    let reply = client.rpc("session.branch_replace", request.clone()).await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&replaced).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": "main"}),
            )
            .await,
    );

    let retried = client.rpc("session.branch_replace", request).await;
    assert_ok(&retried);
    assert_eq!(retried["result"]["branch"]["branchId"], replaced);
    assert_eq!(
        retried["result"]["defaultBranchId"], "main",
        "a finished replacement does not take the default back: {retried}"
    );
    assert_eq!(directory(&mut client, &id).await["defaultBranchId"], "main");

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_submission_that_already_opened_another_line_reports_a_conflict() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let at = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let key = uuid::Uuid::new_v4().to_string();
    let side = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": at - 1,
                "prompt": "separate question", "creationKey": key
            }),
        )
        .await;
    assert_ok(&side);
    let before = branch_ids(&mut client, &id).await;

    let conflict = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": at,
                "submissionId": key, "text": "edited question"
            }),
        )
        .await;
    assert_eq!(
        conflict["error"]["data"]["appError"], "branch_creation_conflict",
        "a submission that already opened a different line is not reported as a moved line: {conflict}"
    );
    replacement_is_unchanged(&mut client, &id, &before).await;

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_default_chosen_during_the_checks_is_not_overridden() {
    let gate = CheckGate::new();
    let (server, agent) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let gate = gate.clone();
        move |builder| {
            builder.require_feature(Feature::new("GatedCheck").session("GatedCheck", {
                let gate = gate.clone();
                move |names| {
                    Ok(Box::new(GatedCheck {
                        checks: names.key()?,
                        gate: gate.clone(),
                    }))
                }
            }));
        }
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let side = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": first - 1, "prompt": "separate question"}),
        )
        .await;
    assert_ok(&side);
    let parent = side["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&parent).await.unwrap();
    let at = submit(&mut client, &id, &parent, "question on the side line").await;
    session.idle(&parent).await.unwrap();

    gate.arm();
    let request = json!({
        "sessionId": id, "parentBranchId": parent, "at": at,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
    });
    let mut editor = Client::new_version(&server, false, 3).await;
    let replacing =
        tokio::spawn(async move { editor.rpc("session.branch_replace", request).await });
    gate.wait_entered().await;
    let chosen = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": first - 1, "prompt": "another question"}),
        )
        .await;
    assert_ok(&chosen);
    let chosen = chosen["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&chosen).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": chosen}),
            )
            .await,
    );
    gate.release();
    let reply = settled(
        "the replacement finishes once the check is released",
        replacing,
    )
    .await
    .unwrap();
    assert_ok(&reply);
    assert_eq!(
        reply["result"]["defaultBranchId"], chosen,
        "a default chosen while the checks run is not overridden: {reply}"
    );
    assert_eq!(directory(&mut client, &id).await["defaultBranchId"], chosen);

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_with_an_attachment_can_be_replaced_twice() {
    let home = tempfile::tempdir().unwrap();
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.path().join("state")),
            ..Default::default()
        },
        dim_agent_attachments::install,
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let at = submit(&mut client, &id, "main", "original").await;
    session.idle("main").await.unwrap();
    let put = client
        .rpc(
            "attachment.put",
            json!({"sessionId": id, "text": "hello notes"}),
        )
        .await;
    assert_ok(&put);
    let first = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": at,
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "user": {"content": [
                    {"type": "text", "text": "first edit text"},
                    {"type": "attachment", "fileId": put["result"]["attachmentId"],
                     "name": "notes.txt", "bytes": 11, "text": "[notes]"}
                ]}
            }),
        )
        .await;
    assert_ok(&first);
    assert_eq!(
        first["result"]["branch"]["branchPoint"],
        at - 1,
        "a message without attachments is cut right before it: {first}"
    );
    let child = first["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    let written = first["result"]["event"]["sequence"].as_u64().unwrap();
    let second = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": child, "at": written,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "second edit text"
            }),
        )
        .await;
    assert_ok(&second);
    assert_eq!(second["result"]["branch"]["parentBranchId"], child);
    assert!(
        second["result"]["branch"]["branchPoint"].as_u64().unwrap() < written,
        "the replaced message and its attachment record stay out of the new line: {second}"
    );
    let second_line = second["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(second_line).await.unwrap();
    let text = sent_text(last_request(&session, second_line).await.as_ref());
    assert!(
        !text.contains("first edit text"),
        "the new line keeps the replaced message out of the model's view: {text}"
    );
    assert!(
        !text.contains("[notes]"),
        "the new line keeps the replaced attachment out of the model's view: {text}"
    );
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_retirement_read_leaves_no_line() {
    let store = Arc::new(RecordingStore::default());
    let (server, agent) = launch_with_store(store.clone(), |_| {}).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let at = submit(&mut client, &id, "main", "original").await;
    session.idle("main").await.unwrap();
    let before = branch_ids(&mut client, &id).await;
    store
        .fail_retirement
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": at,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited"
            }),
        )
        .await;
    assert!(
        !store
            .fail_retirement
            .load(std::sync::atomic::Ordering::SeqCst)
    );
    assert!(reply.get("error").is_some(), "{reply}");
    assert_eq!(directory(&mut client, &id).await["defaultBranchId"], "main");
    assert_eq!(
        branch_ids(&mut client, &id).await,
        before,
        "a failed replacement exposes no line: {reply}"
    );
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replacement_answers_only_after_its_message_is_published() {
    let gate = CheckGate::new();
    let store = Arc::new(RecordingStore::default());
    let (server, agent) = launch_with_store(store.clone(), {
        let gate = gate.clone();
        move |builder| {
            builder.require_feature(Feature::new("GatedCheck").session("GatedCheck", {
                let gate = gate.clone();
                move |names| {
                    Ok(Box::new(GatedCheck {
                        checks: names.key()?,
                        gate: gate.clone(),
                    }))
                }
            }));
        }
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let side = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": first - 1, "prompt": "separate question"}),
        )
        .await;
    assert_ok(&side);
    let parent = side["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&parent).await.unwrap();
    let at = submit(&mut client, &id, &parent, "question on the side line").await;
    session.idle(&parent).await.unwrap();

    gate.arm();
    let submission = uuid::Uuid::new_v4().to_string();
    *store.defer.lock().unwrap() = Some(submission.clone());
    let request = json!({
        "sessionId": id, "parentBranchId": parent, "at": at,
        "submissionId": submission, "text": "edited question"
    });
    let mut editor = Client::new_version(&server, false, 3).await;
    let mut replacing =
        tokio::spawn(async move { editor.rpc("session.branch_replace", request).await });
    gate.wait_entered().await;
    let chosen = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": first - 1, "prompt": "another question"}),
        )
        .await;
    assert_ok(&chosen);
    let chosen = chosen["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&chosen).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": chosen}),
            )
            .await,
    );
    gate.release();
    settled("the new message reaches the store", async {
        while store.held.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let evaluated = tokio::time::timeout(Duration::from_millis(200), &mut replacing).await;
    assert!(
        evaluated.is_err(),
        "the call answers while its message is still unwritten"
    );
    {
        use dim_agent_runtime::TimelineStore;
        let mut defer = store.defer.lock().unwrap();
        let held = std::mem::take(&mut *store.held.lock().unwrap());
        assert!(!held.is_empty());
        for (key, events, publish) in held {
            store.inner.append(key, events, publish).unwrap();
        }
        store
            .holding
            .store(false, std::sync::atomic::Ordering::SeqCst);
        *defer = None;
    }
    let reply = settled("the call answers once its message is written", replacing)
        .await
        .unwrap();
    assert_ok(&reply);
    assert_eq!(
        reply["result"]["defaultBranchId"], chosen,
        "the replacement yielded the default: {reply}"
    );
    let branch = reply["result"]["branch"]["branchId"].as_str().unwrap();
    let returned = reply["result"]["event"]["sequence"].as_u64().unwrap();
    let published_sequence = session.line(branch).unwrap().sequence();
    assert!(
        published_sequence >= returned,
        "the reply precedes the persisted message: {published_sequence} < {returned}"
    );
    session.idle(branch).await.unwrap();
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_that_started_before_the_message_does_not_block_its_replacement() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let line = session.line("main").unwrap();
    let started = line
        .timeline()
        .append(
            EventKind::ExecStarted(dim_agent_types::ExecStartedData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                call_id: "call".into(),
                task_id: "earlier".into(),
                description: "earlier command".into(),
                title: None,
                output_path: String::new(),
                env: None,
            })
            .into(),
        )
        .unwrap();
    published(&session, "main", started.sequence).await;
    let at = submit(&mut client, &id, "main", "later question").await;
    session.idle("main").await.unwrap();
    let ended = line
        .timeline()
        .append(
            EventKind::ExecEnded(dim_agent_types::ExecEndedData {
                task_id: "earlier".into(),
                status: dim_agent_types::ExecStatus::Completed,
                result: dim_agent_types::ToolResult::text("done"),
            })
            .into(),
        )
        .unwrap();
    published(&session, "main", ended.sequence).await;
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": at,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_ok(&reply);
    session
        .idle(reply["result"]["branch"]["branchId"].as_str().unwrap())
        .await
        .unwrap();
    drop(line);
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_out_of_range_position_is_refused_before_any_read() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let before = branch_ids(&mut client, &id).await;
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": 9007199254740991u64,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    replacement_is_unchanged(&mut client, &id, &before).await;

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_replacement_keeps_its_own_unfinished_turn_out_of_recall() {
    let store = Store::new();
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        store.config(),
        dim_agent_capabilities::agent_loop::narrative::recall::install,
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut options = create_with_branch();
    options["tools"] = json!(["branch", "wait", "recall"]);
    let created = client.rpc("session.create", options).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let mut held =
        dim_app_server::storage::timeline_testing::hold_publication(&id, "main", "turn/start");
    submit(&mut client, &id, "main", "first question").await;
    settled("the turn reaches its held publication", held.arrived()).await;
    let queued = session
        .line("main")
        .unwrap()
        .timeline()
        .append(
            EventKind::InputMessage(dim_agent_types::InputMessageData::text(
                "second question",
                Some(dim_agent_types::InputMode::Queue),
            ))
            .into(),
        )
        .unwrap();
    let first = queued.sequence;
    held.release();
    published(&session, "main", first).await;
    session.idle("main").await.unwrap();
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": first,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "tool:recall {}"
            }),
        )
        .await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_for_event(&session, &replaced, "turn/end").await;
    let events = dim_agent_runtime::testing::branch_events(&session, &replaced, ..)
        .await
        .unwrap();
    let result = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => data.results.first().map(|row| &row.result),
            _ => None,
        })
        .expect("recall returned a result");
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let model_text = serde_json::to_string(&result.content).unwrap();
    assert!(
        !model_text.contains("continued on the parent line"),
        "recall keeps the replaced turn out of the model's view: {model_text}"
    );
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_after_selecting_the_parent_leaves_the_default() {
    let gate = CheckGate::new();
    let (server, agent) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let gate = gate.clone();
        move |builder| {
            builder.require_feature(Feature::new("GatedCheck").session("GatedCheck", {
                let gate = gate.clone();
                move |names| {
                    Ok(Box::new(GatedCheck {
                        checks: names.key()?,
                        gate: gate.clone(),
                    }))
                }
            }));
        }
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let side = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": first - 1, "prompt": "separate question"}),
        )
        .await;
    assert_ok(&side);
    let parent = side["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&parent).await.unwrap();
    let at = submit(&mut client, &id, &parent, "question on the side line").await;
    session.idle(&parent).await.unwrap();

    gate.arm();
    let submission = uuid::Uuid::new_v4().to_string();
    let request = json!({
        "sessionId": id, "parentBranchId": parent, "at": at,
        "submissionId": submission, "text": "edited question"
    });
    let mut editor = Client::new_version(&server, false, 3).await;
    let replacing =
        tokio::spawn(async move { editor.rpc("session.branch_replace", request).await });
    gate.wait_entered().await;
    let chosen = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": first - 1, "prompt": "another question"}),
        )
        .await;
    assert_ok(&chosen);
    let chosen = chosen["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&chosen).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": chosen}),
            )
            .await,
    );
    gate.release();
    let reply = settled(
        "the replacement finishes once the check is released",
        replacing,
    )
    .await
    .unwrap();
    assert_ok(&reply);
    assert_eq!(reply["result"]["defaultBranchId"], chosen, "{reply}");
    let branch = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&branch).await.unwrap();

    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": parent}),
            )
            .await,
    );
    let before = branch_ids(&mut client, &id).await;
    let retried = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": parent, "at": at,
                "submissionId": submission, "text": "edited question"
            }),
        )
        .await;
    assert_ok(&retried);
    assert_eq!(retried["result"]["branch"]["branchId"], branch);
    assert_eq!(
        retried["result"]["defaultBranchId"], parent,
        "a retry leaves the parent the user selected as the default: {retried}"
    );
    assert_eq!(branch_ids(&mut client, &id).await, before);
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

async fn own_input(session: &dim_agent_runtime::Session, branch: &str) -> String {
    let events = dim_agent_runtime::testing::branch_events(session, branch, ..)
        .await
        .unwrap();
    let data = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::InputMessage(data) => Some(data),
            _ => None,
        })
        .expect("the line carries its first input");
    serde_json::to_string(&serde_json::json!({"user": data.user, "blocks": data.blocks})).unwrap()
}

async fn first_input_blocks(
    session: &dim_agent_runtime::Session,
    branch: &str,
) -> Vec<(String, Option<String>, bool)> {
    let events = dim_agent_runtime::testing::branch_events(session, branch, ..)
        .await
        .unwrap();
    let data = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::InputMessage(data) => Some(data),
            _ => None,
        })
        .expect("the line carries its first input");
    data.blocks
        .iter()
        .map(|block| {
            let dim_agent_types::InputBlock::Raw { text, key, retire } = block;
            (text.clone(), key.clone(), *retire)
        })
        .collect()
}

async fn child_line(client: &mut Client, session: &str, parent: &str) -> String {
    settled("the line opens its child", async {
        loop {
            let child = directory(client, session).await["branches"]
                .as_array()
                .unwrap()
                .iter()
                .find(|branch| branch["parentBranchId"] == parent)
                .map(|branch| branch["branchId"].as_str().unwrap().to_owned());
            if let Some(child) = child {
                return child;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_child_keeps_the_creation_blocks_of_its_parent() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();

    submit(
        &mut client,
        &id,
        "main",
        "tool:branch {\"action\":\"create\",\"prompt\":\"child work\"}",
    )
    .await;
    let tool = child_line(&mut client, &id, "main").await;
    session.idle(&tool).await.unwrap();
    session.idle("main").await.unwrap();
    submit(&mut client, &id, "main", "second question").await;
    session.idle("main").await.unwrap();
    let head = session.line("main").unwrap().sequence();
    let side = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": head, "prompt": "separate question"}),
        )
        .await;
    assert_ok(&side);
    let user = side["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&user).await.unwrap();

    let tool_blocks = first_input_blocks(&session, &tool).await;
    assert_eq!(tool_blocks.len(), 1, "{tool_blocks:?}");
    assert_eq!(tool_blocks[0].1.as_deref(), Some("branch:line"));
    assert!(!tool_blocks[0].2);
    assert!(
        tool_blocks[0].0.starts_with(&format!(
            "<dim-branch-line branch=\"{tool}\" parent=\"main\" source=\"tool\">"
        )),
        "{}",
        tool_blocks[0].0
    );

    let user_blocks = first_input_blocks(&session, &user).await;
    assert_eq!(user_blocks.len(), 2, "{user_blocks:?}");
    assert_eq!(user_blocks[0].1.as_deref(), Some("branch:line"));
    assert!(!user_blocks[0].2);
    assert!(
        user_blocks[0].0.starts_with(&format!(
            "<dim-branch-line branch=\"{user}\" parent=\"main\" source=\"user\">"
        )),
        "{}",
        user_blocks[0].0
    );
    assert_eq!(user_blocks[1].1.as_deref(), Some("branch:roster"));
    assert!(
        user_blocks[1].2,
        "the roster note opens by retiring the list above: {user_blocks:?}"
    );
    assert!(
        user_blocks[1]
            .0
            .starts_with(&format!("<dim-branch-lines branch=\"{user}\">")),
        "{}",
        user_blocks[1].0
    );
    assert!(
        user_blocks[1]
            .0
            .contains("The list above belongs to line main and names the lines it opened."),
        "{}",
        user_blocks[1].0
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replacement_never_names_the_line_it_replaced() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let side = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": first - 1, "prompt": "separate question"}),
        )
        .await;
    assert_ok(&side);
    let parent = side["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&parent).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": parent}),
            )
            .await,
    );
    submit(
        &mut client,
        &id,
        &parent,
        "tool:branch {\"action\":\"create\",\"prompt\":\"child work\"}",
    )
    .await;
    let child = child_line(&mut client, &id, &parent).await;
    session.idle(&child).await.unwrap();
    session.idle(&parent).await.unwrap();
    wait_branch_text(&session, &parent, "dim-branch-idle").await;
    session.idle(&parent).await.unwrap();

    let at = submit(&mut client, &id, &parent, "question on the side line").await;
    session.idle(&parent).await.unwrap();
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": parent, "at": at,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        )
        .await;
    assert_ok(&reply);
    let replaced = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&replaced).await.unwrap();
    let blocks = first_input_blocks(&session, &replaced).await;
    for (text, _, _) in &blocks {
        assert!(
            !text.contains(&parent),
            "the new line names the line it replaced: {text}"
        );
        assert!(
            !text.contains("has no new activity since you were cut from it"),
            "the new line keeps the parent's movement note open: {text}"
        );
        assert!(
            !text.contains("The list above belongs to line "),
            "the new line keeps the parent's roster open: {text}"
        );
    }
    assert!(
        blocks.iter().any(|(text, key, retire)| *retire
            && key.as_deref() == Some("branch:line")
            && text.contains("The note above was written for another line")),
        "the new line retires the note written for the line it replaced: {blocks:?}"
    );
    assert!(
        blocks.iter().any(|(text, key, retire)| *retire
            && key.as_deref() == Some("branch:roster")
            && text.contains("The list above belongs to another line")),
        "the new line retires the roster of the line it replaced: {blocks:?}"
    );
    let events = dim_agent_runtime::testing::branch_events(&session, &replaced, ..)
        .await
        .unwrap();
    for data in events.iter().filter_map(|event| match &event.kind {
        EventKind::InputMessage(data) => Some(data),
        _ => None,
    }) {
        let blocks = serde_json::to_string(&data.blocks).unwrap();
        assert!(
            !blocks.contains(&parent) && !blocks.contains("dim-branch-parent"),
            "the new line writes no parent note of its own: {blocks}"
        );
    }

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_opening_input_failure_never_exposes_a_line() {
    let store = Arc::new(RecordingStore::default());
    let (server, agent) = launch_with_store(store.clone(), |_| {}).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let at = submit(&mut client, &id, "main", "original").await;
    session.idle("main").await.unwrap();
    let before = branch_ids(&mut client, &id).await;
    let gate = CheckGate::new();
    let submission = uuid::Uuid::new_v4().to_string();
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": at,
        "submissionId": submission, "text": "edited"
    });
    *store.opening_lookup.lock().unwrap() = Some((submission, false, gate.clone()));
    let mut editor = Client::new_version(&server, false, 3).await;
    let attempt = request.clone();
    let pending = tokio::spawn(async move { editor.rpc("session.branch_replace", attempt).await });
    gate.wait_entered().await;
    let during = branch_ids(&mut client, &id).await;
    gate.release();
    let failed = settled("the opening read failed", pending).await.unwrap();
    assert_eq!(
        during, before,
        "a line became selectable before its input was written"
    );
    assert!(failed.get("error").is_some(), "{failed}");
    replacement_is_unchanged(&mut client, &id, &before).await;
    let retry = client.rpc("session.branch_replace", request).await;
    assert_ok(&retry);
    let line = retry["result"]["branch"]["branchId"].as_str().unwrap();
    assert_eq!(retry["result"]["defaultBranchId"], line);
    assert_eq!(
        retry["result"]["event"]["data"]["user"]["content"][0]["text"],
        "edited"
    );
    assert_eq!(branch_ids(&mut client, &id).await.len(), before.len() + 1);
    session.idle(line).await.unwrap();
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_edits_replay_the_committed_input() {
    let gate = CheckGate::new();
    let (server, agent) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let gate = gate.clone();
        move |builder| {
            builder.require_feature(Feature::new("GatedCheck").session("GatedCheck", {
                let gate = gate.clone();
                move |names| {
                    Ok(Box::new(GatedCheck {
                        checks: names.key()?,
                        gate: gate.clone(),
                    }))
                }
            }));
        }
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let at = submit(&mut client, &id, "main", "original").await;
    session.idle("main").await.unwrap();
    let mut request = json!({
        "sessionId": id, "parentBranchId": "main", "at": at,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "slower request"
    });
    let mut editor = Client::new_version(&server, false, 3).await;
    let attempt = request.clone();
    gate.arm();
    let pending = tokio::spawn(async move { editor.rpc("session.branch_replace", attempt).await });
    gate.wait_entered().await;
    request["text"] = json!("written first");
    let winner = client.rpc("session.branch_replace", request).await;
    gate.release();
    let delayed = settled("both editors received a reply", pending)
        .await
        .unwrap();
    assert_ok(&winner);
    assert!(
        delayed.get("error").is_none(),
        "same replacement identity was rejected: {delayed}"
    );
    assert_eq!(delayed["result"], winner["result"]);
    assert!(
        delayed["result"].get("warnings").is_none(),
        "a repeat carries none of its own check warnings: {delayed}"
    );
    assert_eq!(branch_ids(&mut client, &id).await.len(), 2);
    session
        .idle(winner["result"]["defaultBranchId"].as_str().unwrap())
        .await
        .unwrap();
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_after_the_user_ends_the_replacement() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let at = submit(&mut client, &id, "main", "original").await;
    session.idle("main").await.unwrap();
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": at,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited"
    });
    let opened = client.rpc("session.branch_replace", request.clone()).await;
    assert_ok(&opened);
    let line = opened["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(line).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": "main"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId": id, "branchId": line}),
            )
            .await,
    );
    settled("the tree finished ending the replacement", async {
        loop {
            let view = directory(&mut client, &id).await;
            if view["branches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["branchId"] == line && entry["state"] == "ended")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let history = history(&mut client, &id, line).await;
    assert!(
        events_of(&history)
            .iter()
            .any(|event| event["id"] == opened["result"]["event"]["id"])
    );
    let before = branch_ids(&mut client, &id).await;
    let replay = client.rpc("session.branch_replace", request).await;
    assert_eq!(
        replay["error"]["data"]["appError"], "branch_ended",
        "an ended replacement still answers for itself: {replay}"
    );
    assert!(
        replay["error"]["message"].as_str().unwrap().contains(line),
        "{replay}"
    );
    replacement_is_unchanged(&mut client, &id, &before).await;
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        "main",
        "a retry never moves the default"
    );
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

async fn gated_launch(
    store: Arc<RecordingStore>,
    gate: CheckGate,
) -> (RunningServer, dim_agent_runtime::Agent) {
    launch_with_store(store, move |builder| {
        builder.require_feature(Feature::new("GatedCheck").session("GatedCheck", {
            let gate = gate.clone();
            move |names| {
                Ok(Box::new(GatedCheck {
                    checks: names.key()?,
                    gate: gate.clone(),
                }))
            }
        }));
    })
    .await
}

async fn move_at_cut(session: &dim_agent_runtime::Session, gate: &CheckGate) {
    gate.wait_entered().await;
    let event = dim_agent_types::ExtensionEvent::new("test", "noise", json!({})).unwrap();
    let appended = session
        .line("main")
        .unwrap()
        .timeline()
        .append(EventKind::Extension(event).into())
        .unwrap();
    published(session, "main", appended.sequence).await;
    gate.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_followup_answered_during_the_checks_still_refuses_the_replacement() {
    let gate = CheckGate::new();
    let (server, agent) = gated_launch(Arc::new(RecordingStore::default()), gate.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let before = branch_ids(&mut client, &id).await;
    let mut editor = Client::new_version(&server, false, 3).await;
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": first,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
    });
    gate.arm();
    let pending = tokio::spawn(async move { editor.rpc("session.branch_replace", request).await });
    gate.wait_entered().await;
    let followup = submit(&mut client, &id, "main", "meanwhile").await;
    settled("the other turn finishes", session.idle("main"))
        .await
        .unwrap();
    let events = branch_events(&session, "main", followup..).await.unwrap();
    let input = events
        .iter()
        .find(|event| event.sequence == followup)
        .unwrap();
    assert!(events.iter().any(|event| {
        matches!(&event.kind, EventKind::InputConsumed(data) if data.input_id == input.id)
    }));
    assert!(
        events
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TurnEnd(_)))
    );
    gate.release();
    let reply = settled("edit after a completed follow-up", pending)
        .await
        .unwrap();
    let current = directory(&mut client, &id).await;
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        reply["error"]["data"]["appError"], "branch_replace_changed",
        "the intervening input was consumed before rechecking: {reply}, directory: {current}"
    );
    assert_eq!(current["defaultBranchId"], "main");
    assert_eq!(current["branches"].as_array().unwrap().len(), before.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_moves_leave_the_creation_key_free() {
    let gate = CheckGate::new();
    let store = Arc::new(RecordingStore::default());
    let (server, agent) = gated_launch(store.clone(), gate.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let before = branch_ids(&mut client, &id).await;
    let checked = gate.runs();
    let mut editor = Client::new_version(&server, false, 3).await;
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": first,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
    });
    gate.arm();
    let attempt = request.clone();
    let pending = tokio::spawn(async move { editor.rpc("session.branch_replace", attempt).await });
    gate.wait_entered().await;
    store.clear();
    let cuts = [CheckGate::new(), CheckGate::new(), CheckGate::new()];
    store
        .held_cuts
        .lock()
        .unwrap()
        .extend(cuts.iter().cloned().map(|g| (first - 1, g)));
    gate.release();
    for cut in &cuts {
        move_at_cut(&session, cut).await;
    }
    let refused = settled("the third miss is final", pending).await.unwrap();
    assert_eq!(
        refused["error"]["data"]["appError"], "branch_replace_changed",
        "{refused}"
    );
    assert_eq!(gate.runs() - checked, 1);
    let writes = store.writes();
    assert_eq!(
        writes.len(),
        3,
        "only the three noise batches are expected: {writes:?}"
    );
    assert!(
        writes
            .iter()
            .all(|(line, kinds)| line == "main" && kinds.len() == 1 && kinds[0].contains("noise")),
        "{writes:?}"
    );
    replacement_is_unchanged(&mut client, &id, &before).await;
    let retry = client.rpc("session.branch_replace", request.clone()).await;
    assert_ok(&retry);
    let again = client.rpc("session.branch_replace", request).await;
    assert_ok(&again);
    assert_eq!(retry["result"]["event"], again["result"]["event"]);
    assert_eq!(
        retry["result"]["defaultBranchId"],
        retry["result"]["branch"]["branchId"]
    );
    assert_eq!(branch_ids(&mut client, &id).await.len(), before.len() + 1);
    session
        .idle(retry["result"]["defaultBranchId"].as_str().unwrap())
        .await
        .unwrap();
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_same_key_call_that_wins_the_second_attempt_is_reused() {
    let gate = CheckGate::new();
    let store = Arc::new(RecordingStore::default());
    let (server, agent) = gated_launch(store.clone(), gate.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let first = submit(&mut client, &id, "main", "first question").await;
    session.idle("main").await.unwrap();
    let mut editor = Client::new_version(&server, false, 3).await;
    let mut request = json!({
        "sessionId": id, "parentBranchId": "main", "at": first,
        "submissionId": uuid::Uuid::new_v4().to_string(), "text": "slower request"
    });
    gate.arm();
    let attempt = request.clone();
    let pending = tokio::spawn(async move { editor.rpc("session.branch_replace", attempt).await });
    gate.wait_entered().await;
    let one = CheckGate::new();
    let two = CheckGate::new();
    store
        .held_cuts
        .lock()
        .unwrap()
        .extend([(first - 1, one.clone()), (first - 1, two.clone())]);
    gate.release();
    move_at_cut(&session, &one).await;
    two.wait_entered().await;
    request["text"] = json!("winner");
    let winner = client.rpc("session.branch_replace", request).await;
    two.release();
    let delayed = settled("the second attempt reuses the winner", pending)
        .await
        .unwrap();
    assert_ok(&winner);
    assert_ok(&delayed);
    assert_eq!(delayed["result"]["event"], winner["result"]["event"]);
    assert_eq!(
        delayed["result"]["branch"]["branchId"],
        winner["result"]["branch"]["branchId"]
    );
    assert_eq!(
        delayed["result"]["defaultBranchId"],
        winner["result"]["defaultBranchId"]
    );
    assert!(delayed["result"].get("warnings").is_none());
    assert_eq!(branch_ids(&mut client, &id).await.len(), 2);
    session
        .idle(winner["result"]["defaultBranchId"].as_str().unwrap())
        .await
        .unwrap();
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

fn tool_call_chunks(message_id: &str, calls: Vec<ToolCall>) -> Vec<Result<ModelChunk, HostError>> {
    let mut chunks = vec![Ok(ModelChunk::MessageStart {
        message_id: message_id.into(),
    })];
    for call in calls {
        chunks.push(Ok(ModelChunk::ToolStart {
            id: call.id.clone(),
            name: call.name.clone(),
        }));
        chunks.push(Ok(ModelChunk::ToolUse(call)));
    }
    chunks.push(Ok(ModelChunk::MessageStop {
        message_id: message_id.into(),
        reason: ModelStopReason::ToolUse,
    }));
    chunks
}

fn tool_input(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().cloned().expect("a tool input object")
}

struct ToolRoundsModel {
    calls: Arc<AtomicUsize>,
}
impl ModelDriver for ToolRoundsModel {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let message_id = uuid::Uuid::new_v4().to_string();
            let chunks = match index {
                0 => tool_call_chunks(
                    &message_id,
                    vec![ToolCall {
                        id: "echo-call".into(),
                        name: "echo".into(),
                        input: tool_input(json!({"text": "looked up"})),
                    }],
                ),
                1 => tool_call_chunks(
                    &message_id,
                    [("hold-call", "hold"), ("hold-call-2", "hold")]
                        .into_iter()
                        .map(|(id, name)| ToolCall {
                            id: id.into(),
                            name: name.into(),
                            input: tool_input(json!({})),
                        })
                        .collect(),
                ),
                _ => vec![
                    Ok(ModelChunk::MessageStart {
                        message_id: message_id.clone(),
                    }),
                    Ok(ModelChunk::Text("Later answer".into())),
                    Ok(ModelChunk::TextEnd),
                    Ok(ModelChunk::MessageStop {
                        message_id,
                        reason: ModelStopReason::EndTurn,
                    }),
                ],
            };
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

struct StreamingModel {
    calls: Arc<AtomicUsize>,
    entered: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
}
impl ModelDriver for StreamingModel {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        let entered = self.entered.clone();
        let release = self.release.clone();
        Box::pin(async move {
            let message_id = uuid::Uuid::new_v4().to_string();
            if index > 0 {
                let chunks = vec![
                    Ok(ModelChunk::MessageStart {
                        message_id: message_id.clone(),
                    }),
                    Ok(ModelChunk::Text("Later answer".into())),
                    Ok(ModelChunk::TextEnd),
                    Ok(ModelChunk::MessageStop {
                        message_id,
                        reason: ModelStopReason::EndTurn,
                    }),
                ];
                return Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream);
            }
            let stream = futures_util::stream::unfold(
                (0u8, entered, release, message_id),
                |(step, entered, release, message_id)| async move {
                    match step {
                        0 => Some((
                            Ok(ModelChunk::MessageStart {
                                message_id: message_id.clone(),
                            }),
                            (1, entered, release, message_id),
                        )),
                        1 => Some((
                            Ok(ModelChunk::Text("Partial answer".into())),
                            (2, entered, release, message_id),
                        )),
                        2 => {
                            entered.add_permits(1);
                            release
                                .acquire()
                                .await
                                .expect("the release stays open")
                                .forget();
                            Some((Ok(ModelChunk::TextEnd), (3, entered, release, message_id)))
                        }
                        3 => Some((
                            Ok(ModelChunk::MessageStop {
                                message_id: message_id.clone(),
                                reason: ModelStopReason::EndTurn,
                            }),
                            (4, entered, release, message_id),
                        )),
                        _ => None,
                    }
                },
            );
            Ok(Box::pin(stream) as ModelStream)
        })
    }
}

fn message_text(message: &dim_agent_types::Message) -> String {
    match &message.content {
        MessageContent::Text(text) => text.clone(),
        MessageContent::Parts(parts) => parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn tool_use_ids(request: &ModelRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter_map(|message| match &message.content {
            MessageContent::Parts(parts) => Some(parts),
            MessageContent::Text(_) => None,
        })
        .flatten()
        .filter_map(|part| match part {
            MessagePart::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn tool_result_ids(request: &ModelRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter_map(|message| match &message.content {
            MessageContent::Parts(parts) => Some(parts),
            MessageContent::Text(_) => None,
        })
        .flatten()
        .filter_map(|part| match part {
            MessagePart::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
            _ => None,
        })
        .collect()
}

fn tool_names(request: &ModelRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter_map(|message| match &message.content {
            MessageContent::Parts(parts) => Some(parts),
            MessageContent::Text(_) => None,
        })
        .flatten()
        .filter_map(|part| match part {
            MessagePart::ToolUse { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn user_message_at(request: &ModelRequest, needle: &str) -> Option<usize> {
    request
        .messages
        .iter()
        .position(|message| message.role == Role::User && message_text(message).contains(needle))
}

fn first_user_followed_by(request: &ModelRequest, first: &str, second: &str) {
    let first = user_message_at(request, first).expect("the kept user message reaches the model");
    let second = user_message_at(request, second).expect("the edited message reaches the model");
    assert_eq!(
        second,
        first + 1,
        "the shortened history is the first user message directly followed by the edited one: {:?}",
        request.messages
    );
}

async fn model_start_before(session: &dim_agent_runtime::Session, branch: &str, below: u64) -> u64 {
    branch_events(session, branch, ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| event.sequence < below)
        .filter_map(|event| {
            matches!(&event.kind, EventKind::ModelStart(_)).then_some(event.sequence)
        })
        .next_back()
        .expect("the line made a model request before the message")
}

async fn submit_message(
    client: &mut Client,
    session: &str,
    branch: &str,
    text: &str,
) -> (String, u64) {
    submit_mode(client, session, branch, text, "queue").await
}

async fn submit_mode(
    client: &mut Client,
    session: &str,
    branch: &str,
    text: &str,
    mode: &str,
) -> (String, u64) {
    let reply = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": branch, "text": text, "mode": mode}),
        )
        .await;
    assert_ok(&reply);
    event_of(&reply)
}

fn event_of(reply: &Value) -> (String, u64) {
    (
        reply["result"]["event"]["id"].as_str().unwrap().to_owned(),
        reply["result"]["event"]["sequence"].as_u64().unwrap(),
    )
}

async fn wait_input_consumed(session: &dim_agent_runtime::Session, branch: &str, input: &str) {
    settled("the queued message is consumed", async {
        loop {
            let events = branch_events(session, branch, ..).await.unwrap();
            if events.iter().any(|event| {
                matches!(&event.kind, EventKind::InputConsumed(data) if data.input_id == input)
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_sent_while_a_tool_runs_is_replaced_before_the_output_that_called_it() {
    let home = tempfile::tempdir().unwrap();
    let tools = GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with(
        Arc::new(tools.clone()),
        ServerConfig {
            target_home: Some(home.path().join("state")),
            ..Default::default()
        },
        dim_agent_attachments::install,
    )
    .await;
    let (mut client, id, session) =
        created_session(&server, &agent, 4, json!(["branch", "wait", "hold"])).await;
    let first = submit(&mut client, &id, "main", "tool:hold").await;
    settled("the tool runs", tools.started()).await;
    let (first_queued_id, _) =
        submit_message(&mut client, &id, "main", "first queued follow-up").await;
    let file = super::fork::put_attachment(&mut client, &id, "notes.txt", "uploaded notes").await;
    let sent = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id, "branchId": "main",
                "user": {"content": [
                    json!({"type": "text", "text": "second queued follow-up"}), file
                ]}
            }),
        )
        .await;
    assert_ok(&sent);
    let (second_id, second) = event_of(&sent);
    tools.add_permits(1);
    session.idle("main").await.unwrap();
    wait_input_consumed(&session, "main", &first_queued_id).await;
    wait_input_consumed(&session, "main", &second_id).await;
    session.idle("main").await.unwrap();

    let start = model_start_before(&session, "main", second).await;
    assert!(
        start > first,
        "the tool call belongs to the first model output"
    );
    let reply = replace_at(&mut client, &id, "main", second, "edited follow-up").await;
    assert_eq!(
        reply["result"]["branch"]["branchPoint"],
        start - 1,
        "the new line starts right before the model output that made the tool call: {reply}"
    );
    let line = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&line).await.unwrap();
    let request = last_request(&session, &line).await;
    let text = sent_text(request.as_ref());
    assert!(text.contains("tool:hold"), "{text}");
    assert!(text.contains("edited follow-up"), "{text}");
    assert!(!text.contains("first queued follow-up"), "{text}");
    assert!(!text.contains("second queued follow-up"), "{text}");
    assert!(!text.contains("[file]"), "{text}");
    assert!(
        tool_use_ids(request.as_ref()).is_empty(),
        "the discarded tool call never reaches the new line: {request:?}"
    );
    assert!(
        tool_result_ids(request.as_ref()).is_empty(),
        "the discarded tool result never reaches the new line: {request:?}"
    );
    first_user_followed_by(request.as_ref(), "tool:hold", "edited follow-up");

    let after = events_of(&history(&mut client, &id, "main").await);
    assert!(
        carries(&after, "first queued follow-up") && carries(&after, "second queued follow-up"),
        "the original line keeps both queued messages"
    );
    assert_eq!(directory(&mut client, &id).await["defaultBranchId"], line);
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": id, "branchId": "main"}),
            )
            .await,
    );
    assert!(carries(
        &events_of(&history(&mut client, &id, "main").await),
        "tool:hold"
    ));

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_steered_messages_are_adopted_into_one_request_as_consecutive_users() {
    let tools = GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with_agent(Arc::new(tools.clone()), ServerConfig::default()).await;
    let (mut client, id, session) =
        created_session(&server, &agent, 3, json!(["branch", "wait", "hold"])).await;
    submit(&mut client, &id, "main", "tool:hold").await;
    settled("the tool runs", tools.started()).await;
    submit_mode(&mut client, &id, "main", "first steered message", "steer").await;
    submit_mode(&mut client, &id, "main", "second steered message", "steer").await;
    tools.add_permits(1);
    session.idle("main").await.unwrap();

    let request = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ModelCall(data) => Some(data.request.clone()),
            _ => None,
        })
        .find(|request| {
            let text = sent_text(request.as_ref());
            text.contains("first steered message") && text.contains("second steered message")
        })
        .expect("one request carries both steered messages");
    first_user_followed_by(
        request.as_ref(),
        "first steered message",
        "second steered message",
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_earlier_finished_round_stays_while_an_output_with_several_tools_is_left_out() {
    let tools = GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let model = Arc::new(ToolRoundsModel {
        calls: Arc::new(AtomicUsize::new(0)),
    });
    let (server, agent) =
        launch_with_model(Arc::new(tools.clone()), model, ServerConfig::default()).await;
    let (mut client, id, session) = created_session(
        &server,
        &agent,
        3,
        json!(["branch", "wait", "hold", "echo"]),
    )
    .await;
    let first = submit(&mut client, &id, "main", "first question").await;
    settled("both held tools run", tools.started_many(2)).await;
    let reported = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| matches!(event.kind, EventKind::ToolResult(_)))
        .count();
    assert_eq!(
        reported, 1,
        "the message is sent while both held tools run and only the finished round has reported"
    );
    let (second_id, second) = submit_message(&mut client, &id, "main", "queued follow-up").await;
    tools.add_permits(2);
    session.idle("main").await.unwrap();
    wait_input_consumed(&session, "main", &second_id).await;
    session.idle("main").await.unwrap();

    let calls = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolCall(data) => Some(data.calls.len()),
            _ => None,
        })
        .max()
        .expect("the output called its tools");
    assert_eq!(calls, 2, "one output made both tool calls");
    let start = model_start_before(&session, "main", second).await;
    assert!(start > first, "the holds belong to the second model output");
    let reply = replace_at(&mut client, &id, "main", second, "edited follow-up").await;
    assert_eq!(
        reply["result"]["branch"]["branchPoint"],
        start - 1,
        "the cut keeps the finished round and leaves out the whole output of holds: {reply}"
    );
    let line = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&line).await.unwrap();
    let request = last_request(&session, &line).await;
    let text = sent_text(request.as_ref());
    assert!(text.contains("first question"), "{text}");
    assert!(text.contains("edited follow-up"), "{text}");
    assert!(!text.contains("queued follow-up"), "{text}");
    assert_eq!(
        tool_names(request.as_ref()),
        vec!["echo".to_owned()],
        "the finished round stays and only its call remains: {request:?}"
    );
    let uses = tool_use_ids(request.as_ref());
    let results = tool_result_ids(request.as_ref());
    assert_eq!(uses.len(), 1, "{request:?}");
    assert_eq!(
        results, uses,
        "the kept tool call carries its result: {request:?}"
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_sent_while_the_model_is_writing_is_replaced_before_its_output() {
    let model = Arc::new(StreamingModel {
        calls: Arc::new(AtomicUsize::new(0)),
        entered: Arc::new(tokio::sync::Semaphore::new(0)),
        release: Arc::new(tokio::sync::Semaphore::new(0)),
    });
    let gate = model.entered.clone();
    let release = model.release.clone();
    let (server, agent) =
        launch_with_model(Arc::new(MockTools), model, ServerConfig::default()).await;
    let (mut client, id, session) =
        created_session(&server, &agent, 3, json!(["branch", "wait"])).await;
    let first = submit(&mut client, &id, "main", "first question").await;
    settled("the model writes its output", async {
        gate.acquire().await.expect("the gate stays open").forget();
    })
    .await;
    let (steer_id, steer) =
        submit_mode(&mut client, &id, "main", "steered follow-up", "steer").await;
    release.add_permits(1);
    session.idle("main").await.unwrap();
    wait_input_consumed(&session, "main", &steer_id).await;
    session.idle("main").await.unwrap();

    let start = model_start_before(&session, "main", steer).await;
    assert!(start > first, "the message arrived during the first output");
    let reply = replace_at(&mut client, &id, "main", steer, "edited follow-up").await;
    assert_eq!(
        reply["result"]["branch"]["branchPoint"],
        start - 1,
        "the unfinished output is left out as a whole: {reply}"
    );
    let line = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&line).await.unwrap();
    let request = last_request(&session, &line).await;
    let text = sent_text(request.as_ref());
    assert!(text.contains("edited follow-up"), "{text}");
    assert!(text.contains("first question"), "{text}");
    assert!(!text.contains("Partial answer"), "{text}");
    assert!(!text.contains("steered follow-up"), "{text}");
    assert!(tool_use_ids(request.as_ref()).is_empty(), "{request:?}");
    first_user_followed_by(request.as_ref(), "first question", "edited follow-up");

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_server_returns_the_same_replaced_line_for_the_same_submission() {
    let store = Store::new();
    let tools = GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with_agent(Arc::new(tools.clone()), store.config()).await;
    let (mut client, id, session) =
        created_session(&server, &agent, 3, json!(["branch", "wait", "hold"])).await;
    submit(&mut client, &id, "main", "tool:hold").await;
    settled("the tool runs", tools.started()).await;
    let (second_id, second) = submit_message(&mut client, &id, "main", "queued follow-up").await;
    tools.add_permits(1);
    session.idle("main").await.unwrap();
    wait_input_consumed(&session, "main", &second_id).await;
    session.idle("main").await.unwrap();

    let submission = uuid::Uuid::new_v4().to_string();
    let request = json!({
        "sessionId": id, "parentBranchId": "main", "at": second,
        "submissionId": submission, "text": "edited follow-up"
    });
    let reply = client.rpc("session.branch_replace", request.clone()).await;
    assert_ok(&reply);
    let line = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let branch_point = reply["result"]["branch"]["branchPoint"].clone();
    let answer = reply["result"]["event"].clone();
    session.idle(&line).await.unwrap();

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let tools = GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with_agent(Arc::new(tools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    let session = agent.get_session(&id).unwrap();
    let retried = client.rpc("session.branch_replace", request).await;
    assert_ok(&retried);
    assert_eq!(retried["result"]["event"], answer);
    assert_eq!(retried["result"]["branch"]["branchId"], line);
    assert_eq!(retried["result"]["branch"]["branchPoint"], branch_point);
    assert_eq!(directory(&mut client, &id).await["defaultBranchId"], line);
    assert!(carries(
        &events_of(&history(&mut client, &id, &line).await),
        "edited follow-up"
    ));
    assert!(carries(
        &events_of(&history(&mut client, &id, "main").await),
        "queued follow-up"
    ));

    let fresh = replace_at(&mut client, &id, "main", second, "edited after restart").await;
    let new_line = fresh["result"]["branch"]["branchId"].as_str().unwrap();
    assert_ne!(new_line, line.as_str());
    assert_eq!(
        fresh["result"]["branch"]["branchPoint"],
        model_start_before(&session, "main", second).await - 1
    );
    session.idle(new_line).await.unwrap();
    let request = last_request(&session, new_line).await;
    first_user_followed_by(&request, "tool:hold", "edited after restart");
    assert!(tool_use_ids(&request).is_empty() && tool_result_ids(&request).is_empty());
    let events = branch_events(&session, new_line, ..).await.unwrap();
    assert!(events.iter().any(|event| matches!(&event.kind,
        EventKind::Text(data) if data.delta.contains("Echo: edited after restart"))));
    assert!(events.iter().any(|event| matches!(&event.kind,
        EventKind::TurnEnd(data)
            if matches!(data.outcome, dim_agent_types::TurnOutcome::Completed { .. }))));

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_command_started_by_the_discarded_tool_refuses_the_replacement() {
    let tools = GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with_agent(Arc::new(tools.clone()), ServerConfig::default()).await;
    let (mut client, id, session) =
        created_session(&server, &agent, 3, json!(["branch", "wait", "hold"])).await;
    submit(&mut client, &id, "main", "tool:hold").await;
    settled("the tool runs", tools.started()).await;
    let parent = session.line("main").unwrap();
    let started = parent
        .timeline()
        .append(
            EventKind::ExecStarted(dim_agent_types::ExecStartedData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                call_id: "hold-call".into(),
                task_id: "task-7".into(),
                description: "sleep 900".into(),
                title: None,
                output_path: String::new(),
                env: None,
            })
            .into(),
        )
        .unwrap();
    published(&session, "main", started.sequence).await;
    drop(parent);
    let (second_id, second) = submit_message(&mut client, &id, "main", "queued follow-up").await;
    tools.add_permits(1);
    session.idle("main").await.unwrap();
    wait_input_consumed(&session, "main", &second_id).await;
    session.idle("main").await.unwrap();

    let before_branches = branch_ids(&mut client, &id).await;
    let before = history(&mut client, &id, "main").await["events"].clone();
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": second,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited follow-up"
            }),
        )
        .await;
    assert_eq!(
        reply["error"]["data"]["appError"], "branch_replace_background",
        "{reply}"
    );
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("task-7")),
        "{reply}"
    );
    replacement_is_unchanged(&mut client, &id, &before_branches).await;
    assert_eq!(
        history(&mut client, &id, "main").await["events"],
        before,
        "a refused replacement leaves the conversation unchanged"
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_second_message_of_a_rewritten_queue_batch_can_be_replaced() {
    let home = tempfile::tempdir().unwrap();
    let tools = GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with(
        Arc::new(tools.clone()),
        ServerConfig {
            target_home: Some(home.path().join("state")),
            ..Default::default()
        },
        dim_agent_attachments::install,
    )
    .await;
    let (mut client, id, session) =
        created_session(&server, &agent, 4, json!(["branch", "hold"])).await;
    let (message, _companion) =
        super::fork::rewritten_queue_batch(&mut client, &id, "main", "tool:hold", tools.started())
            .await;
    assert_ok(
        &client
            .rpc("session.stop", json!({"sessionId": id, "branchId": "main"}))
            .await,
    );
    session.idle("main").await.unwrap();
    settled("the rewritten queue is consumed", async {
        loop {
            let events = branch_events(&session, "main", ..).await.unwrap();
            let consumed = events
                .iter()
                .filter(|event| {
                    event.sequence > message && matches!(&event.kind, EventKind::InputConsumed(_))
                })
                .count();
            if consumed >= 2 && !session.state("main").is_ok_and(|state| state.running) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    session.idle("main").await.unwrap();

    let second = message + 2;
    let start = model_start_before(&session, "main", second).await;
    let reply = replace_at(&mut client, &id, "main", second, "edited second").await;
    assert_eq!(
        reply["result"]["branch"]["branchPoint"],
        start - 1,
        "the rewritten batch is left out as a whole: {reply}"
    );
    let line = reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&line).await.unwrap();
    let request = last_request(&session, &line).await;
    let text = sent_text(request.as_ref());
    assert!(text.contains("edited second"), "{text}");
    assert!(!text.contains("rewritten first"), "{text}");
    assert!(!text.contains("queued second"), "{text}");
    assert!(tool_use_ids(request.as_ref()).is_empty(), "{request:?}");

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}
