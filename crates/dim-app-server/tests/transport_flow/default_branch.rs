use super::deletion::Store;
use super::*;
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_runtime::SessionLines;
use dim_agent_types::{ModelConfig, ModelSelection, ProviderReasoningConfig, RequestMetadata};

fn error_name(value: &Value) -> &str {
    value["error"]["data"]["appError"].as_str().unwrap()
}

fn with_branch() -> Value {
    json!({
        "cwd": std::env::temp_dir(),
        "tools": ["branch", "wait"],
        "permissionPolicy": {"preset": "full-access"}
    })
}

fn with_branch_and_approvals() -> Value {
    json!({
        "cwd": std::env::temp_dir(),
        "tools": ["branch", "confirm"],
        "permissionPolicy": {"preset": "workspace-write", "allowedTools": ["branch"]}
    })
}

struct ApprovalTools;
impl ToolDriver for ApprovalTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = MockTools.definitions();
        definitions.push(ToolDefinition {
            risk: Some("execute_process".into()),
            ..dim_agent_capabilities::tool_registry::definition(
                "confirm",
                "An action the user must approve",
                json!({"type":"object"}),
            )
        });
        definitions
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        if call.name != "confirm" {
            return MockTools.execute(call, context, cancel);
        }
        Box::pin(async move { Ok(ToolResult::text("Approved")) })
    }
}

async fn through(client: &mut Client, session: &str, branch: &str) -> u64 {
    let page = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":branch,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&page);
    page["result"]["through"].as_u64().unwrap()
}

pub(super) async fn open_line(
    client: &mut Client,
    session: &str,
    parent: &str,
    prompt: &str,
) -> String {
    let at = through(client, session, parent).await;
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":session,"parentBranchId":parent,"at":at,"prompt":prompt}),
        )
        .await;
    assert_ok(&created);
    created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub(super) async fn directory(client: &mut Client, session: &str) -> Value {
    let reply = client
        .rpc("session.branches", json!({"sessionId":session}))
        .await;
    assert_ok(&reply);
    reply["result"].clone()
}

async fn switch(client: &mut Client, session: &str, branch: &str) -> Value {
    client
        .rpc(
            "session.branch_set_default",
            json!({"sessionId":session,"branchId":branch}),
        )
        .await
}

async fn notes(client: &mut Client, session: &str, branch: &str) -> Vec<String> {
    let page = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":branch,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&page);
    page["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|event| {
            event["data"]["blocks"]
                .as_array()?
                .iter()
                .filter_map(|block| block["text"].as_str())
                .find(|text| text.starts_with("<dim-branch-line ") && text.contains(" default=\""))
                .map(str::to_owned)
        })
        .collect()
}

async fn wait_running(session: &dim_agent_runtime::Session, branch: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !session.state(branch).is_ok_and(|state| state.running) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the line starts its turn");
}

pub(super) async fn wait_notes(client: &mut Client, session: &str, branch: &str, count: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while notes(client, session, branch).await.len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{branch} reaches {count} notes"));
}

async fn wait_submission(client: &mut Client, session: &str, branch: &str, submission: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let page = client
                .rpc(
                    "session.history",
                    json!({"sessionId":session,"branchId":branch,"after":0,"limit":256}),
                )
                .await;
            assert_ok(&page);
            let held = page["result"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["data"]["submission_id"] == json!(submission));
            if held {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{branch} holds {submission}"));
}

async fn holds_input(client: &mut Client, session: &str, branch: &str, submission: &str) -> bool {
    let page = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":branch,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&page);
    page["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["data"]["submission_id"] == json!(submission))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_branch_default_reports_the_new_line_and_writes_the_notes() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    assert_eq!(directory(&mut client, &id).await["defaultBranchId"], "main");

    let moved = switch(&mut client, &id, &b).await;
    assert_ok(&moved);
    assert_eq!(moved["result"]["defaultBranchId"], json!(b));
    assert_eq!(
        session.default_branch().unwrap(),
        b,
        "the tree reads the line the fact names"
    );
    wait_notes(&mut client, &id, &b, 1).await;
    assert_eq!(
        notes(&mut client, &id, "main").await.len(),
        0,
        "the root receives no note"
    );
    let note = notes(&mut client, &id, &b).await;
    assert!(
        note[0].contains("default=\"true\""),
        "the new default branch is told it may open a line: {}",
        note[0]
    );
    let moved_directory = directory(&mut client, &id).await;
    assert_eq!(moved_directory["defaultBranchId"], json!(b));
    assert_eq!(
        moved_directory["branches"][0]["branchId"],
        json!("main"),
        "the root still comes first"
    );

    assert_ok(&switch(&mut client, &id, "main").await);
    wait_notes(&mut client, &id, &b, 2).await;
    let kept = notes(&mut client, &id, &b).await;
    assert_eq!(kept.len(), 2);
    assert!(
        kept[0].contains("default=\"true\""),
        "B keeps the note it received on the way in"
    );
    assert!(
        kept[1].contains("default=\"false\""),
        "and gains one on the way out"
    );
    assert_eq!(directory(&mut client, &id).await["defaultBranchId"], "main");

    let c = open_line(&mut client, &id, "main", "c").await;
    session.idle(&c).await.unwrap();
    assert_ok(&switch(&mut client, &id, &b).await);
    wait_notes(&mut client, &id, &b, 3).await;
    assert_ok(&switch(&mut client, &id, &c).await);
    wait_notes(&mut client, &id, &c, 1).await;
    wait_notes(&mut client, &id, &b, 3).await;
    assert_eq!(
        (
            notes(&mut client, &id, "main").await.len(),
            notes(&mut client, &id, &b).await.len(),
            notes(&mut client, &id, &c).await.len()
        ),
        (0, 4, 1),
        "main gets none, B one for each of the four moves it took part in, C one for the move to it"
    );
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        json!(c)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_switch_writes_nothing() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    let c = open_line(&mut client, &id, "main", "c").await;
    session.idle(&c).await.unwrap();

    let already = switch(&mut client, &id, "main").await;
    assert_eq!(error_name(&already), "branch_already_default");
    let unknown = switch(&mut client, &id, "missing-line").await;
    assert_eq!(error_name(&unknown), "session_invalid_input");
    assert_ok(
        &client
            .rpc("session.branch_end", json!({"sessionId":id,"branchId":c}))
            .await,
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let rows = directory(&mut client, &id).await;
            let ended = rows["branches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["branchId"] == json!(c) && row["state"] == json!("ended"));
            if ended {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the end is recorded");
    let ended = switch(&mut client, &id, &c).await;
    assert_eq!(error_name(&ended), "branch_ended");
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        "main",
        "no refusal moved the default branch"
    );
    assert_eq!(
        (
            notes(&mut client, &id, "main").await.len(),
            notes(&mut client, &id, &b).await.len(),
            notes(&mut client, &id, &c).await.len()
        ),
        (0, 0, 0),
        "no refusal wrote a note"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v1_submit_stays_on_the_root_after_a_switch() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut legacy = Client::new_version(&server, false, 1).await;
    let created = legacy.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    assert_ok(&switch(&mut client, &id, &b).await);
    assert_eq!(session.default_branch().unwrap(), b);

    let after = through(&mut client, &id, "main").await;
    assert_ok(&legacy.rpc("session.attach", json!({"sessionId":id})).await);
    assert_ok(
        &legacy
            .rpc("session.submit", json!({"sessionId":id,"text":"from v1"}))
            .await,
    );
    session.idle("main").await.unwrap();
    let through = through(&mut client, &id, "main").await;
    let events = receive_events_through(&mut legacy, after, through).await;
    assert!(
        events
            .iter()
            .any(|event| event["type"] == json!("turn") && event["name"] == json!("end")),
        "the v1 stream shows the turn that ran on the root: {events:?}"
    );
    let root = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&root);
    assert!(
        root["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == json!("input")
                && event["data"]["user"]["content"][0]["text"] == json!("from v1")),
        "the root holds the v1 input: {root}"
    );
    let line = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":b,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&line);
    assert!(
        !line["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == json!("input")
                && event["data"]["user"]["content"][0]["text"] == json!("from v1")),
        "the line the default names holds no v1 input: {line}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_keeps_the_root_sequence_beside_the_default_cursor() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"root turn"}),
            )
            .await,
    );
    session.idle("main").await.unwrap();
    assert_ok(&switch(&mut client, &id, &b).await);
    wait_notes(&mut client, &id, &b, 1).await;
    let root_before = through(&mut client, &id, "main").await;
    let line_before = through(&mut client, &id, &b).await;
    let attached = client.rpc("session.attach", json!({"sessionId":id})).await;
    assert_ok(&attached);
    assert_eq!(
        attached["result"]["sequence"],
        json!(root_before),
        "the record's own sequence is the root's"
    );
    assert_eq!(attached["result"]["defaultBranch"]["branchId"], json!(b));
    assert_eq!(
        attached["result"]["defaultBranch"]["sequence"],
        json!(line_before),
        "the cursor names the line the conversation is on"
    );

    for text in ["line turn one", "line turn two"] {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":b,"text":text}),
                )
                .await,
        );
        session.idle(&b).await.unwrap();
    }
    let line_head = through(&mut client, &id, &b).await;
    let root_head = through(&mut client, &id, "main").await;
    assert!(line_head > root_head, "the line is the longer one now");
    let attached = client.rpc("session.attach", json!({"sessionId":id})).await;
    assert_ok(&attached);
    assert_eq!(
        attached["result"]["sequence"],
        json!(root_head),
        "a longer line never becomes the root's cutoff"
    );
    assert_eq!(
        attached["result"]["defaultBranch"],
        json!({"branchId":b,"sequence":line_head})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_checks_the_default_lines_model_and_effort() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt_model(&session, "main", "alpha", Some("low")).await;

    let line = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&line).await.unwrap();
    adopt_model(&session, &line, "beta", Some("high")).await;
    assert_ok(&switch(&mut client, &id, &line).await);

    let attached = attach_expecting(
        &mut client,
        &id,
        json!({"modelId":"beta","reasoningEffort":"high"}),
    )
    .await;
    assert_ok(&attached);
    assert_eq!(attached["result"]["defaultBranch"]["branchId"], json!(line));

    let root_model = attach_expecting(&mut client, &id, json!({"modelId":"alpha"})).await;
    assert_eq!(mismatch_field(&root_model), "modelId");
    let root_effort = attach_expecting(
        &mut client,
        &id,
        json!({"modelId":"beta","reasoningEffort":"low"}),
    )
    .await;
    assert_eq!(mismatch_field(&root_effort), "reasoningEffort");

    assert_ok(&switch(&mut client, &id, "main").await);
    assert_ok(
        &attach_expecting(
            &mut client,
            &id,
            json!({"modelId":"alpha","reasoningEffort":"low"}),
        )
        .await,
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_checks_the_default_lines_permission_preset_through_its_chain() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();

    set_preset(&session, "main", "read-only").await;
    let line = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&line).await.unwrap();
    assert_ok(&switch(&mut client, &id, &line).await);
    assert_ok(&attach_expecting(&mut client, &id, json!({"permissionPreset":"read-only"})).await);

    set_preset(&session, &line, "full-access").await;
    assert_ok(&attach_expecting(&mut client, &id, json!({"permissionPreset":"full-access"})).await);
    let root_preset =
        attach_expecting(&mut client, &id, json!({"permissionPreset":"read-only"})).await;
    assert_eq!(mismatch_field(&root_preset), "permissionPreset");

    assert_ok(&switch(&mut client, &id, "main").await);
    assert_ok(&attach_expecting(&mut client, &id, json!({"permissionPreset":"read-only"})).await);

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_checks_a_permission_preset_after_its_line_ends() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();

    let line = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&line).await.unwrap();
    set_preset(&session, &line, "read-only").await;
    assert_ok(&switch(&mut client, &id, &line).await);
    wait_notes(&mut client, &id, &line, 1).await;
    session.idle(&line).await.unwrap();
    let pinned = through(&mut client, &id, &line).await;

    let hold = server
        .hold_next_attach_check()
        .expect("the ConnectionHub exists");
    let attach = client
        .send(
            "session.attach",
            json!({"sessionId":id,"expectedConfig":{"permissionPreset":"read-only"}}),
        )
        .await;
    hold.entered.notified().await;
    assert_ok(&switch(&mut client, &id, "main").await);
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":line.clone()}),
            )
            .await,
    );
    hold.release.notify_one();
    let reply = client.response(attach).await;
    assert_ok(&reply);
    assert_eq!(
        reply["result"]["defaultBranch"],
        json!({"branchId":line,"sequence":pinned}),
        "the reply keeps the line and cursor the check used: {reply}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

fn selection(model: &str, effort: Option<&str>) -> ModelSelection {
    ModelSelection {
        provider_id: "mock".into(),
        model_id: model.into(),
        capability_snapshot: None,
        config: effort.map(|effort| ModelConfig {
            reasoning: Some(ProviderReasoningConfig {
                effort: Some(effort.into()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        metadata: effort.map(|_| RequestMetadata {
            extensions: [("providerProtocol".to_owned(), json!("anthropic"))]
                .into_iter()
                .collect(),
            ..Default::default()
        }),
    }
}

async fn adopt_model(
    session: &dim_agent_runtime::Session,
    branch: &str,
    model: &str,
    effort: Option<&str>,
) {
    session
        .line(branch)
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(selection(model, effort)),
            ..Default::default()
        })
        .await
        .unwrap();
}

async fn attach_expecting(client: &mut Client, session: &str, expected: Value) -> Value {
    client
        .rpc(
            "session.attach",
            json!({"sessionId":session,"expectedConfig":expected}),
        )
        .await
}

fn mismatch_field(reply: &Value) -> &str {
    assert_eq!(
        reply["error"]["data"]["appError"], "session_config_mismatch",
        "{reply}"
    );
    reply["error"]["message"]
        .as_str()
        .unwrap()
        .strip_prefix("Session configuration differs: ")
        .unwrap_or_else(|| panic!("a field name: {reply}"))
}

pub(super) async fn set_preset(session: &dim_agent_runtime::Session, branch: &str, preset: &str) {
    use dim_agent_capabilities::permission::{Permission, PermissionState};

    let expected = session
        .line(branch)
        .map(|owner| owner.get::<PermissionState>())
        .unwrap()
        .expect("the line publishes its permission state")
        .version;
    let policy = serde_json::from_value(json!({
        "preset":preset,"allowedTools":["branch","wait"],"disallowedTools":[]
    }))
    .unwrap();
    session
        .line(branch)
        .and_then(|owner| owner.service::<Permission>())
        .unwrap()
        .update(expected, policy)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branches_read_advertises_an_open_default() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    assert_ok(&switch(&mut client, &id, &b).await);

    let hold = server
        .hold_next_branches()
        .expect("the ConnectionHub exists");
    let read = client
        .send("session.branches", json!({"sessionId":id}))
        .await;
    hold.entered.notified().await;
    assert_ok(&switch(&mut client, &id, "main").await);
    assert_ok(
        &client
            .rpc("session.branch_end", json!({"sessionId":id,"branchId":b}))
            .await,
    );
    hold.release.notify_one();
    let reply = client.response(read).await;
    assert_ok(&reply);
    let default = reply["result"]["defaultBranchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(default, "main", "the move is in the answer: {reply}");
    let row = reply["result"]["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["branchId"] == json!(default))
        .unwrap_or_else(|| panic!("the default is in the directory: {reply}"));
    assert_eq!(
        row["state"], "open",
        "the advertised default accepts input: {reply}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_without_a_branch_targets_the_default_branch() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    assert_ok(&switch(&mut client, &id, &b).await);
    let line_head = through(&mut client, &id, &b).await;
    let root_head = through(&mut client, &id, "main").await;
    assert_ne!(line_head, root_head, "the two lines have their own heads");

    let submission = uuid::Uuid::new_v4().to_string();
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"submissionId":submission,"text":"hello"}),
        )
        .await;
    assert_ok(&submitted);
    wait_submission(&mut client, &id, &b, &submission).await;
    assert!(
        !holds_input(&mut client, &id, "main", &submission).await,
        "the input is not written on the root"
    );
    assert_ok(&client.rpc("session.idle", json!({"sessionId":id})).await);

    let idle = client.rpc("session.idle", json!({"sessionId":id})).await;
    assert_ok(&idle);
    assert_eq!(
        idle["result"]["sequence"],
        json!(through(&mut client, &id, &b).await),
        "the idle cutoff is the default branch's"
    );
    let stop = client
        .rpc(
            "session.stop",
            json!({"sessionId":id,"reason":"check the line"}),
        )
        .await;
    assert_ok(&stop);
    assert_eq!(
        stop["result"]["sequence"],
        json!(through(&mut client, &id, &b).await),
        "the stop names the default branch"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_change_acts_on_the_line_it_names() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    assert_ok(&switch(&mut client, &id, &b).await);

    let profile = client
        .rpc(
            "agent.create",
            json!({"profile":{"name":"Reviewer","description":"","systemPrompt":"Review.","tools":[],"model":{"providerId":"mock","modelId":"deterministic"}}}),
        )
        .await;
    assert_ok(&profile);
    let reviewer = profile["result"]["agentId"].as_str().unwrap().to_owned();
    let unnamed = client
        .rpc(
            "session.agent.update",
            json!({"sessionId":id,"agentId":reviewer}),
        )
        .await;
    assert_ok(&unnamed);
    assert_eq!(unnamed["result"]["outcome"], "adopted");
    assert_eq!(
        adopted(&mut client, &id, &b).await.as_deref(),
        Some(reviewer.as_str())
    );
    assert_eq!(
        adopted(&mut client, &id, "main").await,
        None,
        "the update acted on the default branch, not the root"
    );
    assert_ok(
        &client
            .rpc(
                "session.agent.update",
                json!({"sessionId":id,"branchId":"main","agentId":reviewer}),
            )
            .await,
    );
    assert_eq!(
        adopted(&mut client, &id, "main").await.as_deref(),
        Some(reviewer.as_str()),
        "the named line is the one that changes"
    );
}

async fn adopted(client: &mut Client, session: &str, branch: &str) -> Option<String> {
    let reply = client
        .rpc(
            "session.agent.get",
            json!({"sessionId":session,"branchId":branch}),
        )
        .await;
    assert_ok(&reply);
    reply["result"]["agentId"].as_str().map(str::to_owned)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_catalog_reads_running_and_activity_from_the_default_branch() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    assert_ok(&switch(&mut client, &id, &b).await);

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"text":"tool:wait {\"millis\":5000}"}),
            )
            .await,
    );
    wait_running(&session, &b).await;
    let working = client.rpc("session.catalog", json!({})).await;
    assert_ok(&working);
    let row = working["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == json!(id))
        .expect("the Session is listed")
        .clone();
    assert_eq!(row["running"], true, "the default branch is working");

    assert_ok(&switch(&mut client, &id, "main").await);
    let rooted = client.rpc("session.catalog", json!({})).await;
    assert_ok(&rooted);
    let row = rooted["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == json!(id))
        .expect("the Session is listed")
        .clone();
    assert_eq!(
        row["running"], false,
        "the root is idle, so the Session is not working on it"
    );

    assert_ok(&switch(&mut client, &id, &b).await);
    assert_ok(&client.rpc("session.idle", json!({"sessionId":id})).await);
    let settled = client.rpc("session.catalog", json!({})).await;
    assert_ok(&settled);
    let row = settled["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == json!(id))
        .expect("the Session is listed")
        .clone();
    assert_eq!(row["running"], false);
    let line_activity = newest_activity(&mut client, &id, &b).await;
    let root_activity = newest_activity(&mut client, &id, "main").await;
    assert!(
        line_activity > root_activity,
        "the line has the newer activity: {line_activity} vs {root_activity}"
    );
    assert_eq!(
        row["updatedAt"],
        json!(line_activity),
        "the Session reads recent by its default branch"
    );
    let summaries = client.rpc("session.summaries", json!({})).await;
    assert_ok(&summaries);
    let summary = summaries["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == json!(id))
        .expect("the Session is summarised")
        .clone();
    assert_eq!(summary["updatedAt"], json!(line_activity));
}

async fn newest_activity(client: &mut Client, session: &str, branch: &str) -> u64 {
    let page = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":branch,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&page);
    page["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| {
            let (kind, name) = (
                event["type"].as_str().unwrap_or_default(),
                event["name"].as_str().unwrap_or_default(),
            );
            (kind == "input" && name == "message" && event["data"]["user"].is_object())
                || (kind == "turn" && name == "end")
                || (kind == "branch" && name == "create")
        })
        .map(|event| event["create_at"].as_u64().unwrap())
        .max()
        .unwrap_or(0)
}

async fn catalog_row(client: &mut Client, session: &str) -> Value {
    let listed = client.rpc("session.catalog", json!({})).await;
    assert_ok(&listed);
    listed["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == json!(session))
        .unwrap_or_else(|| panic!("{session} is listed: {listed}"))
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_republishes_the_new_defaults_activity() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":b,"text":"line turn"}),
            )
            .await,
    );
    session.idle(&b).await.unwrap();
    let line_activity = newest_activity(&mut client, &id, &b).await;
    let root_activity = newest_activity(&mut client, &id, "main").await;
    assert!(
        line_activity > root_activity,
        "the line is the newer one: {line_activity} vs {root_activity}"
    );
    assert_eq!(
        catalog_row(&mut client, &id).await["updatedAt"],
        json!(root_activity),
        "the root is the default while the line works"
    );

    assert_ok(&switch(&mut client, &id, &b).await);
    assert_eq!(
        catalog_row(&mut client, &id).await["updatedAt"],
        json!(line_activity),
        "the switch publishes the line's own activity, not the switch's time"
    );

    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"root turn"}),
            )
            .await,
    );
    session.idle("main").await.unwrap();
    let root_activity = newest_activity(&mut client, &id, "main").await;
    assert!(
        root_activity > line_activity,
        "the root is the newer one now: {root_activity} vs {line_activity}"
    );
    assert_eq!(
        catalog_row(&mut client, &id).await["updatedAt"],
        json!(line_activity),
        "a non-default line's turn does not move the catalog"
    );
    assert_ok(&switch(&mut client, &id, "main").await);
    assert_eq!(
        catalog_row(&mut client, &id).await["updatedAt"],
        json!(root_activity),
        "the move back publishes the root's activity"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v3_client_is_offered_the_switch_and_older_clients_are_not() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut older = Client::new_version(&server, false, 2).await;
    assert_eq!(older.features, Value::Null);
    let created = older.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.branch_set_default")),
        "{:?}",
        client.features
    );
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();

    assert_ok(&older.rpc("session.attach", json!({"sessionId":id})).await);
    let refused = older
        .rpc(
            "session.branch_set_default",
            json!({"sessionId":id,"branchId":b}),
        )
        .await;
    assert_eq!(error_name(&refused), "unknown_method");
    assert_ok(&switch(&mut client, &id, &b).await);
    assert_ok(
        &older
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"older client"}),
            )
            .await,
    );
    assert!(
        !older.notices.iter().any(|notice| {
            notice["params"]["event"]["type"] == json!("branch")
                && notice["params"]["event"]["name"] == json!("default")
        }),
        "a v2 client sees no new kind: {:?}",
        older.notices
    );
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&history);
    assert!(
        history["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == json!("branch") && event["name"] == json!("default")),
        "a v3 client reads the new kind"
    );
    assert_ok(
        &older
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pending_approval_answers_on_the_line_that_asked() {
    let (server, agent) = launch_with_agent(Arc::new(ApprovalTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", with_branch_and_approvals())
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    assert_ok(&switch(&mut client, &id, &b).await);
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"text":"tool:confirm {}"}),
            )
            .await,
    );
    let notice = client.notice("approval.request").await;
    assert_eq!(notice["params"]["branchId"], json!(b));
    let request_id = notice["params"]["requestId"].clone();
    assert_ok(&switch(&mut client, &id, "main").await);
    assert_ok(
        &client
            .rpc(
                "approval.respond",
                json!({"sessionId":id,"branchId":b,"requestId":request_id,"decision":"allow"}),
            )
            .await,
    );
    session.idle(&b).await.unwrap();
    let page = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":b,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&page);
    assert!(
        page["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == json!("step") && event["name"] == json!("tool-result")),
        "the approved call ran on the line that asked: {page}"
    );
    let root = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&root);
    assert!(
        !root["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == json!("step") && event["name"] == json!("tool-result")),
        "the root ran nothing"
    );
    assert_eq!(
        directory(&mut client, &id).await["defaultBranchId"],
        "main",
        "the move stands"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn continuing_on_a_line_after_a_switch_survives_a_restart() {
    let store = Store::new();
    let config = store.config();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let b = open_line(&mut client, &id, "main", "work on the parser").await;
    session.idle(&b).await.unwrap();

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":b,
                    "text":"tool:wait {\"millis\":1,\"text\":\"cached-result\"}"}),
            )
            .await,
    );
    session.idle(&b).await.unwrap();
    assert_ok(&switch(&mut client, &id, &b).await);
    let first = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"submissionId":first,"text":"use the result"}),
            )
            .await,
    );
    wait_submission(&mut client, &id, &b, &first).await;
    assert!(!holds_input(&mut client, &id, "main", &first).await);
    session.idle(&b).await.unwrap();

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let reply = directory(&mut client, &id).await;
    assert_eq!(
        reply["defaultBranchId"],
        json!(b),
        "the fact survives the restart"
    );
    let second = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"submissionId":second,"text":"still here"}),
            )
            .await,
    );
    let session = agent.get_session(&id).unwrap();
    wait_submission(&mut client, &id, &b, &second).await;
    assert!(!holds_input(&mut client, &id, "main", &second).await);
    session.idle(&b).await.unwrap();

    assert_ok(&switch(&mut client, &id, "main").await);
    let third = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"submissionId":third,"text":"back on the root"}),
            )
            .await,
    );
    wait_submission(&mut client, &id, "main", &third).await;
    session.idle("main").await.unwrap();
}
