use super::deletion::Store;
use super::fork::{
    attachment_companion, attachment_server, events_json, import_image, put_attachment,
    rewritten_queue_batch, settle, submit_blocks,
};
use super::*;
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::testing::chain_events;
use dim_agent_types::AgentEvent;

async fn turn_on(client: &mut Client, session: &str, branch: &str, text: &str) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":branch,"text":text}),
            )
            .await,
    );
    settle(client, session, branch).await;
}

fn assert_branch_excludes(
    events: &[Arc<AgentEvent>],
    message: &str,
    file: Option<&Value>,
    prefix: &str,
) {
    let json = events_json(events);
    assert!(json.contains(prefix), "the branch keeps the prefix: {json}");
    assert!(
        events.iter().all(|event| event.id != message),
        "the branch keeps the message out"
    );
    assert!(
        attachment_companion(events, message).is_none(),
        "the branch keeps the attachment record out"
    );
    if let Some(file) = file {
        let file_id = file["fileId"].as_str().unwrap();
        assert!(
            !json.contains(file_id),
            "the branch holds no event that names the file: {file_id}"
        );
    }
}

fn create_with_branch() -> Value {
    json!({
        "cwd": std::env::temp_dir(),
        "tools": ["branch"],
        "permissionPolicy": {"allowedTools": ["branch"]}
    })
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

async fn open_line(client: &mut Client, session: &str, parent: &str, prompt: &str) -> String {
    let at = through(client, session, parent).await;
    open_line_at(client, session, parent, at, prompt).await
}

async fn open_line_at(
    client: &mut Client,
    session: &str,
    parent: &str,
    at: u64,
    prompt: &str,
) -> String {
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

async fn directory(client: &mut Client, session: &str) -> Vec<Value> {
    let reply = client
        .rpc("session.branches", json!({"sessionId":session}))
        .await;
    assert_ok(&reply);
    reply["result"]["branches"].as_array().unwrap().clone()
}

fn row<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["branchId"] == id)
        .unwrap_or_else(|| panic!("{id} is missing: {rows:?}"))
}

fn create_failed_facts(store: &Store, session: &str, line: &str) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT count(*) FROM timeline_events WHERE session_id=?1 AND branch_id='main' AND kind='branch/create-failed' AND instr(body,?2)>0",
            [session, line],
            |row| row.get(0),
        )
        .unwrap()
}

async fn own_end(client: &mut Client, session: &str, branch: &str) -> u64 {
    let line = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":branch,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&line);
    line["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|event| event["type"] == "branch" && event["name"] == "end")
        .unwrap_or_else(|| panic!("{branch} holds its own end: {line}"))["sequence"]
        .as_u64()
        .unwrap()
}

async fn published_head(session: &dim_agent_runtime::Session, branch: &str, at_least: u64) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while session.sequence(branch).unwrap() < at_least {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the parent publishes what the tree recorded");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branches_list_main_and_its_lines_and_read_an_ended_line_through_its_head() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.branches")),
        "the feature is advertised: {:?}",
        client.features
    );
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let child = open_line(&mut client, &id, "main", "child work").await;
    session.idle(&child).await.unwrap();
    let grandchild = open_line(&mut client, &id, &child, "grand work").await;
    session.idle(&grandchild).await.unwrap();

    let rows = directory(&mut client, &id).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0]["branchId"], "main", "main comes first: {rows:?}");
    assert_eq!(rows[0]["state"], "open");
    assert!(rows[0].get("endEvent").is_none());
    let open = row(&rows, &child);
    assert_eq!(open["state"], "open");
    assert!(open["purpose"].is_null());
    assert!(open["cutMessages"].is_null());
    let detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    assert_ok(&detail);
    assert_eq!(detail["result"]["purpose"], "child work");
    assert!(detail["result"]["cutMessages"].is_null());
    assert_eq!(open["parentBranchId"], "main");
    assert!(open["branchPoint"].as_u64().is_some(), "{open}");
    assert!(open["createEvent"].as_u64().is_some(), "{open}");
    assert_eq!(open["source"]["kind"], "user", "{open}");
    assert_eq!(row(&rows, &grandchild)["parentBranchId"], child);

    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );
    let rows = directory(&mut client, &id).await;
    let ended = row(&rows, &child);
    let cascaded = row(&rows, &grandchild);
    assert_eq!(ended["state"], "ended", "{rows:?}");
    assert_eq!(ended["endEvent"], own_end(&mut client, &id, &child).await);
    assert_eq!(ended["head"], session.sequence(&child).unwrap());
    assert_eq!(cascaded["state"], "ended");
    let detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    assert_ok(&detail);
    assert_eq!(detail["result"]["end"]["source"]["kind"], "host");
    let detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId":id,"branchId":grandchild}),
        )
        .await;
    assert_ok(&detail);
    assert_eq!(detail["result"]["end"]["ancestor"], child);
    assert_eq!(
        cascaded["endEvent"],
        own_end(&mut client, &id, &grandchild).await
    );
    assert_eq!(cascaded["head"], session.sequence(&grandchild).unwrap());
    assert_eq!(rows[0]["state"], "open", "main stays open");

    let head = ended["head"].as_u64().unwrap();
    let read = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":child,"after":0,"limit":256,"through":head}),
        )
        .await;
    assert_ok(&read);
    assert_eq!(read["result"]["done"], true, "{read}");
    assert_eq!(read["result"]["through"], head);
    assert!(read["result"]["events"].as_array().unwrap().len() > 1);

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branches_answer_the_same_directory_after_a_restart() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let child = open_line(&mut client, &id, "main", "child work").await;
    session.idle(&child).await.unwrap();
    let grandchild = open_line(&mut client, &id, &child, "grand work").await;
    session.idle(&grandchild).await.unwrap();
    let open = open_line(&mut client, &id, "main", "second child").await;
    session.idle(&open).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );
    let before = directory(&mut client, &id).await;
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let after = directory(&mut client, &id).await;
    assert_eq!(before.len(), after.len(), "{after:?}");
    for was in &before {
        let branch_id = was["branchId"].as_str().unwrap();
        let now = row(&after, branch_id);
        for field in [
            "parentBranchId",
            "branchPoint",
            "createEvent",
            "state",
            "purpose",
            "cutMessages",
            "end",
        ] {
            assert_eq!(
                was.get(field),
                now.get(field),
                "{branch_id} keeps {field}: {now}"
            );
        }
        if was["state"] == "ended" {
            assert!(now["source"].is_null());
            assert_eq!(was["head"], now["head"], "{branch_id} keeps its fixed head");
            assert_eq!(
                was["endEvent"], now["endEvent"],
                "{branch_id} keeps its end"
            );
            let detail = client
                .rpc(
                    "session.branch.get",
                    json!({"sessionId":id,"branchId":branch_id}),
                )
                .await;
            assert_ok(&detail);
            assert_eq!(detail["result"]["source"], was["source"]);
        } else {
            assert_eq!(was.get("source"), now.get("source"));
            assert!(
                now["head"].as_u64().unwrap() >= was["head"].as_u64().unwrap(),
                "{branch_id} head moves forward: {now}"
            );
        }
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fork_lists_the_lines_that_ended_before_the_fork() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let child = open_line(&mut client, &id, "main", "child work").await;
    session.idle(&child).await.unwrap();
    let main_head = session.sequence("main").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );
    published_head(&session, "main", main_head + 1).await;
    let ended = row(&directory(&mut client, &id).await, &child).clone();
    let at = through(&mut client, &id, "main").await;
    let forked = client
        .rpc("session.fork", json!({"sessionId":id,"at":at}))
        .await;
    assert_ok(&forked);
    let fork = forked["result"]["sessionId"].as_str().unwrap().to_owned();

    let rows = directory(&mut client, &fork).await;
    assert_eq!(rows[0]["branchId"], "main", "{rows:?}");
    let copied = row(&rows, &child);
    assert_eq!(copied["state"], "ended", "{rows:?}");
    assert_eq!(copied["endEvent"], ended["endEvent"]);
    assert_eq!(copied["parentBranchId"], "main");
    let read = client
        .rpc(
            "session.history",
            json!({"sessionId":fork,"branchId":child,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&read);
    assert!(
        read["result"]["events"].as_array().unwrap().is_empty(),
        "the fork holds none of the line's events: {read}"
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branches_require_v3_and_the_session() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let mut v2 = Client::new_version(&server, false, 2).await;
    let refused = v2.rpc("session.branches", json!({"sessionId":id})).await;
    assert_eq!(refused["error"]["code"], -32601, "{refused}");
    assert_eq!(
        refused["error"]["data"]["appError"], "unknown_method",
        "{refused}"
    );
    drop(v2);

    assert_ok(&client.rpc("session.close", json!({"sessionId":id})).await);
    let closed = client
        .rpc("session.branches", json!({"sessionId":id}))
        .await;
    assert_eq!(
        closed["error"]["data"]["appError"], "session_closed",
        "{closed}"
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

struct HoldModel;
impl HoldModel {
    fn text(message: &dim_agent_types::Message) -> String {
        match &message.content {
            dim_agent_types::MessageContent::Text(text) => text.clone(),
            dim_agent_types::MessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    dim_agent_types::MessagePart::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
    fn calls(
        message_id: &str,
        calls: &[(&str, &str, Value)],
    ) -> Vec<dim_agent_capabilities::host::ModelChunk> {
        use dim_agent_capabilities::host::{ModelChunk, ModelStopReason};
        let mut chunks = vec![ModelChunk::MessageStart {
            message_id: message_id.into(),
        }];
        for (id, name, input) in calls {
            chunks.push(ModelChunk::ToolStart {
                id: (*id).into(),
                name: (*name).into(),
            });
            chunks.push(ModelChunk::ToolUse(dim_agent_types::ToolCall {
                id: (*id).into(),
                name: (*name).into(),
                input: serde_json::from_value(input.clone()).expect("tool input"),
            }));
        }
        chunks.push(ModelChunk::MessageStop {
            message_id: message_id.into(),
            reason: ModelStopReason::ToolUse,
        });
        chunks
    }
}
impl dim_agent_capabilities::host::ModelDriver for HoldModel {
    fn invoke(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        connection: dim_agent_capabilities::host::ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, dim_agent_capabilities::host::ModelStream> {
        let holding = dim_agent_capabilities::defaults::adapters::EchoModel::last_message(&request)
            .is_some_and(|message| {
                message.role == dim_agent_types::Role::User && Self::text(message).trim() == "hold"
            });
        if holding {
            return Box::pin(async {
                Ok(Box::pin(futures_util::stream::iter(
                    Self::calls(
                        "hold-batch",
                        &[
                            (
                                "hold-end",
                                "branch",
                                json!({"action":"end","content":"the work is done"}),
                            ),
                            ("hold-wait", "wait", json!({"millis":20000})),
                        ],
                    )
                    .into_iter()
                    .map(Ok),
                ))
                    as dim_agent_capabilities::host::ModelStream)
            });
        }
        dim_agent_capabilities::defaults::adapters::EchoModel.invoke(request, connection, cancel)
    }
}

async fn launch_holding() -> (RunningServer, dim_agent_runtime::Agent) {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    defaults::mock_model_hosts_with_model(
        &mut builder,
        dim_agent_capabilities::history::HistoryRenderer::default(),
        Arc::new(HoldModel),
    );
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    use std::os::unix::fs::PermissionsExt;
    let socket_dir = tempfile::Builder::new()
        .prefix("dim-server-test-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .expect("a socket directory under /tmp");
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.path().join("server.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokio::spawn(async move {
        let _socket_dir = socket_dir;
        std::future::pending::<()>().await;
    });
    let agent = server.agent().unwrap();
    (server, agent)
}

async fn open_tool_line(
    client: &mut Client,
    session: &dim_agent_runtime::Session,
    id: &str,
) -> String {
    let text = format!(
        "tool:branch {}",
        json!({"action": "create", "prompt": "watch the tests"})
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":text}),
            )
            .await,
    );
    session.idle("main").await.unwrap();
    let child = session
        .branches()
        .into_iter()
        .find(|info| info.parent.as_deref() == Some("main"))
        .expect("main opened a line")
        .id;
    session.idle(&child).await.unwrap();
    child
}

async fn row_in_state(client: &mut Client, id: &str, line: &str, state: &str) -> Value {
    let waited = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let rows = directory(client, id).await;
            let row = row(&rows, line).clone();
            if row["state"] == state {
                return row;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    waited.unwrap_or_else(|_| panic!("{line} never read {state}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_whose_end_is_pending_reads_ending_on_the_wire() {
    let (server, agent) = launch_holding().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "tools": ["branch", "wait"],
                "permissionPolicy": {"allowedTools": ["branch", "wait"]}
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    let child = open_tool_line(&mut client, &session, &id).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":child,"text":"hold"}),
            )
            .await,
    );
    let ending = row_in_state(&mut client, &id, &child, "ending").await;
    let end = own_end(&mut client, &id, &child).await;
    assert_eq!(
        ending["endEvent"], end,
        "the pending end is the line's own branch/end"
    );
    assert!(
        ending["head"].as_u64().unwrap() >= end,
        "the ending head includes the committed end: {ending}"
    );
    assert_ok(
        &client
            .rpc("session.stop", json!({"sessionId":id,"branchId":child}))
            .await,
    );
    let ended = row_in_state(&mut client, &id, &child, "ended").await;
    assert_eq!(
        ended["endEvent"], end,
        "the turn's end closes the same event: {ended}"
    );
    assert_eq!(ended["head"], session.sequence(&child).unwrap());
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

async fn launch_prompt_sources(
    store: &Store,
    today: Arc<std::sync::Mutex<String>>,
) -> (RunningServer, dim_agent_runtime::Agent, std::path::PathBuf) {
    let home_dir = private_temp_dir("dp-");
    let home = home_dir.path().to_path_buf();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install_with_prompt_capability(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
    );
    builder.session_value(Arc::new(
        dim_agent_capabilities::permission::PermissionRules::empty(),
    ));
    defaults::mock_model_hosts(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    dim_agent_capabilities::prompt::sources::install_with_clock(
        &mut builder,
        Arc::new(move || today.lock().unwrap().clone()),
        Duration::from_millis(10),
    );
    let platform = Arc::new(prompt_platform(&home));
    builder.plugin(move |_| Ok(Box::new(PromptPlatform(platform.clone()))));
    let mut config = store.config();
    config.unix_path = Some(home.join("server.sock"));
    let server = serve(builder, config).await.unwrap();
    hold_temp_dir(home_dir);
    let agent = server.agent().unwrap();
    (server, agent, home)
}

fn prompt_platform(home: &std::path::Path) -> dim_agent_capabilities::host_platform::HostPlatform {
    use dim_agent_capabilities::host_platform::{HostFacts, Os, ShellStatus, testing};
    testing::platform_with(HostFacts {
        home: home.to_owned(),
        os: Os::Linux,
        arch: "x64".into(),
        timezone: Some("Asia/Shanghai".into()),
        shell: ShellStatus::Unavailable {
            code: "PROMPT_BRANCH",
            reason: "the flow runs no command".into(),
        },
        ..HostFacts::default()
    })
}

struct PromptPlatform(Arc<dim_agent_capabilities::host_platform::HostPlatform>);
impl rutis::host::DynPlugin for PromptPlatform {
    fn name(&self) -> &str {
        "PromptBranchPlatform"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        Vec::new()
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            ctx.provide_as::<dim_agent_capabilities::host_platform::HostPlatform>(self.0.clone())?;
            Ok(rutis::host::Effect::Done)
        })
    }
}

fn delivers(event: &Value, text: &str) -> bool {
    event["type"] == "input"
        && event["name"] == "message"
        && event["data"]["blocks"].as_array().is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block["text"].as_str() == Some(text))
        })
}

async fn until_delivered(client: &mut Client, session: &str, text: &str) -> u64 {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let page = client
                .rpc(
                    "session.history",
                    json!({"sessionId":session,"branchId":"main","after":0,"limit":256}),
                )
                .await;
            assert_ok(&page);
            if page["result"]["events"]
                .as_array()
                .is_some_and(|events| events.iter().any(|event| delivers(event, text)))
            {
                return page["result"]["through"].as_u64().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the periodic check appends the value")
}

fn sent_text(request: &dim_agent_types::ModelRequest) -> String {
    request
        .messages
        .iter()
        .map(|message| match &message.content {
            dim_agent_types::MessageContent::Text(text) => text.clone(),
            dim_agent_types::MessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    dim_agent_types::MessagePart::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn last_request(
    session: &dim_agent_runtime::Session,
    branch: &str,
) -> Arc<dim_agent_types::ModelRequest> {
    use dim_agent_runtime::testing::branch_events;
    let events = branch_events(session, branch, ..).await.unwrap();
    events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            dim_agent_types::EventKind::ModelCall(data) => Some(data.request.clone()),
            _ => None,
        })
        .expect("the branch made a model request")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passive_operator_inputs_are_inherited_at_the_submission_cut() {
    use dim_agent_runtime::testing::branch_events;
    use dim_agent_types::{Message, Role};

    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let observations = ["build passed", "release tagged"];
    let mut cuts = Vec::new();
    for text in observations {
        let reply = client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","mode":"append","text":text}),
            )
            .await;
        assert_ok(&reply);
        cuts.push(reply["result"]["event"]["sequence"].as_u64().unwrap());
    }
    let expected = observations.map(|text| Arc::new(Message::text(Role::User, text)));
    let early = open_line_at(&mut client, id, "main", cuts[0], "early").await;
    let first = open_line_at(&mut client, id, "main", cuts[1], "summarize").await;
    let second = open_line_at(&mut client, id, "main", cuts[1], "explain").await;
    for (child, prompt, count) in [
        (&early, "early", 1),
        (&first, "summarize", 2),
        (&second, "explain", 2),
    ] {
        session.idle(child).await.unwrap();
        let request = last_request(&session, child).await;
        assert_eq!(
            serde_json::to_string(&request.messages[..count]).unwrap(),
            serde_json::to_string(&expected[..count]).unwrap()
        );
        let suffix = &request.messages[count..];
        assert!(suffix.contains(&Arc::new(Message::text(Role::User, prompt))));
        assert!(!suffix.iter().any(|message| expected.contains(message)));
    }
    session.idle("main").await.unwrap();
    let parent = branch_events(&session, "main", ..).await.unwrap();
    assert!(!parent.iter().any(|event| matches!(
        event.kind,
        EventKind::TurnStart(_) | EventKind::ModelCall(_) | EventKind::InputConsumed(_)
    )));
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let session = agent.get_session(id).unwrap();
    let nested = open_line(&mut client, id, &first, "nested").await;
    session.idle(&nested).await.unwrap();
    let request = last_request(&session, &nested).await;
    assert!(request.messages.starts_with(&expected));

    for mode in ["queue", "steer"] {
        let text = format!("parent only {mode}");
        let reply = client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":text,"mode":mode}),
            )
            .await;
        assert_ok(&reply);
        let at = reply["result"]["event"]["sequence"].as_u64().unwrap();
        session.idle("main").await.unwrap();
        let child = open_line_at(&mut client, id, "main", at, "inspect").await;
        session.idle(&child).await.unwrap();
        let request = last_request(&session, &child).await;
        assert!(!sent_text(&request).contains(&text));
        for request in [last_request(&session, "main").await, request] {
            assert!(
                request
                    .messages
                    .iter()
                    .filter(|m| expected.contains(m))
                    .eq(expected.iter())
            );
        }
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

const NEW_DAY: &str = "<dim-state source=\"dim/environment/date\">2026-10-01</dim-state>";
const OLD_DAY: &str = "<dim-state source=\"dim/environment/date\">2026-09-30</dim-state>";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_cut_before_main_consumes_an_adopted_state_change_carries_the_new_value() {
    let store = Store::new();
    let today = Arc::new(std::sync::Mutex::new("2026-09-30".to_owned()));
    let (server, agent, home) = launch_prompt_sources(&store, today.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home,
                "tools": ["branch"],
                "permissionPolicy": {"allowedTools": ["branch"]}
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"first"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let session = agent.get_session(&id).unwrap();
    let first = last_request(&session, "main").await;
    assert_eq!(
        sent_text(&first).matches(OLD_DAY).count(),
        1,
        "main's first request carries the date it started with"
    );

    *today.lock().unwrap() = "2026-10-01".to_owned();
    let at = until_delivered(&mut client, &id, NEW_DAY).await;
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child work"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
            .await,
    );

    let first = last_request(&session, &child).await;
    let text = sent_text(&first);
    assert_eq!(
        text.matches(NEW_DAY).count(),
        1,
        "the line's first request carries the value main adopted before the cut:\n{text}"
    );
    assert_eq!(
        text.matches(OLD_DAY).count(),
        1,
        "the inherited prefix still carries the value it started with:\n{text}"
    );

    let forked = client
        .rpc("session.fork", json!({"sessionId":id,"at":at}))
        .await;
    assert_ok(&forked);
    let fork = forked["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":fork,"branchId":"main","text":"after the fork"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":fork,"branchId":"main"}))
            .await,
    );
    let fork_session = agent.get_session(&fork).unwrap();
    let first = last_request(&fork_session, "main").await;
    assert_eq!(
        sent_text(&first).matches(NEW_DAY).count(),
        1,
        "the fork consumes the pending input it copied"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

const RULE_REVOKE: &str = "<dim-rule source=\"dim/instructions/project\" scope=\"branch\" op=\"revoke\">\nThis rule no longer applies to branch. Other scopes are unaffected.\n</dim-rule>";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_cut_before_main_consumes_a_removed_rule_does_not_keep_it_live() {
    let store = Store::new();
    let today = Arc::new(std::sync::Mutex::new("2026-09-30".to_owned()));
    let (server, agent, home) = launch_prompt_sources(&store, today).await;
    std::fs::write(home.join("AGENTS.md"), "RULE-ONE").unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home,
                "tools": ["branch"],
                "permissionPolicy": {"allowedTools": ["branch"]}
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"first"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let session = agent.get_session(&id).unwrap();
    let first = last_request(&session, "main").await;
    assert_eq!(
        sent_text(&first).matches("RULE-ONE").count(),
        1,
        "main's first request carries the rule it started with"
    );

    std::fs::remove_file(home.join("AGENTS.md")).unwrap();
    let at = until_delivered(&mut client, &id, RULE_REVOKE).await;
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child work"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
            .await,
    );

    let first = last_request(&session, &child).await;
    let text = sent_text(&first);
    let set = text
        .find("RULE-ONE")
        .expect("the inherited prefix still shows the rule");
    let revoke = text
        .find(RULE_REVOKE)
        .expect("the line revokes the rule the prefix still shows");
    assert!(set < revoke, "the revoke follows the rule it ends:\n{text}");
    assert_eq!(
        text.matches(RULE_REVOKE).count(),
        1,
        "the rule is revoked once:\n{text}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reloaded_line_does_not_deliver_an_undelivered_ancestor_change_again() {
    let store = Store::new();
    let today = Arc::new(std::sync::Mutex::new("2026-09-30".to_owned()));
    let (server, agent, home) = launch_prompt_sources(&store, today.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home,
                "tools": ["branch"],
                "permissionPolicy": {"allowedTools": ["branch"]}
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"first"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let session = agent.get_session(&id).unwrap();
    *today.lock().unwrap() = "2026-10-01".to_owned();
    let at = until_delivered(&mut client, &id, NEW_DAY).await;
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child work"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
            .await,
    );
    let first = last_request(&session, &child).await;
    assert_eq!(
        sent_text(&first).matches(NEW_DAY).count(),
        1,
        "the line re-adopts the value before its first request"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent, _) = launch_prompt_sources(&store, today).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":child,"text":"after the reload"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
            .await,
    );
    let session = agent.get_session(&id).unwrap();
    let reloaded = last_request(&session, &child).await;
    let text = sent_text(&reloaded);
    assert_eq!(
        text.matches(NEW_DAY).count(),
        1,
        "the reloaded line keeps the value once, from its own consumed block:\n{text}"
    );
    assert_eq!(
        text.matches(OLD_DAY).count(),
        1,
        "the inherited prefix still carries the value it started with:\n{text}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

async fn deliveries(session: &dim_agent_runtime::Session, branch: &str, text: &str) -> usize {
    use dim_agent_runtime::testing::chain_events;
    let events = chain_events(session, branch, ..).await.unwrap();
    events
        .iter()
        .filter(|event| match &event.kind {
            dim_agent_types::EventKind::InputMessage(data) => data.blocks.iter().any(|block| {
                matches!(block, dim_agent_types::InputBlock::Raw { text: carried, .. } if carried == text)
            }),
            _ => false,
        })
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_main_does_not_deliver_one_adopted_value_again() {
    let store = Store::new();
    let today = Arc::new(std::sync::Mutex::new("2026-09-30".to_owned()));
    let (server, agent, home) = launch_prompt_sources(&store, today.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": home, "tools": []}))
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"first"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let session = agent.get_session(&id).unwrap();
    *today.lock().unwrap() = "2026-10-01".to_owned();
    until_delivered(&mut client, &id, NEW_DAY).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        deliveries(&session, "main", NEW_DAY).await,
        1,
        "one adopted value is one delivery input"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    let (server, agent, _) = launch_prompt_sources(&store, today).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"after the reload"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let session = agent.get_session(&id).unwrap();
    assert_eq!(
        deliveries(&session, "main", NEW_DAY).await,
        1,
        "the reloaded line does not deliver the value again"
    );
    let reloaded = last_request(&session, "main").await;
    assert_eq!(
        sent_text(&reloaded).matches(NEW_DAY).count(),
        1,
        "the reloaded request carries the value once"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

async fn open_line_with_title(
    client: &mut Client,
    session: &str,
    parent: &str,
    prompt: &str,
    title: &str,
) -> String {
    let at = through(client, session, parent).await;
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":session,"parentBranchId":parent,"at":at,"prompt":prompt,"title":title}),
        )
        .await;
    assert_ok(&created);
    assert_eq!(created["result"]["branch"]["title"], title);
    created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[derive(Debug, serde::Deserialize)]
struct LegacyEvent {
    #[serde(default)]
    id: String,
    sequence: u64,
    create_at: u64,
    #[serde(default)]
    parent_call_id: Option<String>,
    r#type: String,
    name: String,
    data: Value,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyBranchCreate {
    at: dim_agent_types::BranchCreateAt,
    source: dim_agent_types::BranchSource,
    branch: String,
    prompt: String,
}

fn legacy_branch_create(event: &Value) -> LegacyBranchCreate {
    let event: LegacyEvent = serde_json::from_value(event.clone()).unwrap();
    assert_eq!(
        (event.r#type.as_str(), event.name.as_str()),
        ("branch", "create"),
        "{event:?}"
    );
    assert!(event.sequence > 0 && event.create_at > 0);
    assert!(!event.id.is_empty(), "{event:?}");
    assert!(event.parent_call_id.is_none(), "{event:?}");
    serde_json::from_value(event.data).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_create_and_the_directory_carry_a_lines_title() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();

    let child = open_line_with_title(
        &mut client,
        &id,
        "main",
        "watch the tests\nreport once",
        "ci watch",
    )
    .await;
    session.idle(&child).await.unwrap();

    let events = chain_events(&session, "main", ..).await.unwrap();
    let create = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::BranchCreate(data) if data.branch == child => Some(data.clone()),
            _ => None,
        })
        .expect("the parent records the creation");
    assert_eq!(create.title.as_deref(), Some("ci watch"));
    assert_eq!(create.prompt, "watch the tests\nreport once");

    use dim_agent_runtime::testing::branch_events;
    let first = branch_events(&session, &child, ..)
        .await
        .unwrap()
        .into_iter()
        .find_map(|event| match &event.kind {
            EventKind::InputMessage(data) => data.user.clone(),
            _ => None,
        })
        .expect("the line's first input");
    assert_eq!(
        first.content,
        vec![dim_agent_types::ContentBlock::Text {
            text: "watch the tests\nreport once".into(),
        }],
        "the first input is the prompt alone"
    );

    let rows = directory(&mut client, &id).await;
    assert_eq!(rows[0]["branchId"], "main", "{rows:?}");
    assert!(
        rows[0].get("title").is_none(),
        "the root carries no title: {rows:?}"
    );
    assert_eq!(row(&rows, &child)["title"], "ci watch");
    let detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    assert_ok(&detail);
    assert_eq!(detail["result"]["title"], "ci watch");
    assert_eq!(detail["result"]["purpose"], "watch the tests");

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_without_a_title_is_named_by_its_prompts_first_line() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let child = open_line(&mut client, &id, "main", "watch the tests\nreport once").await;
    session.idle(&child).await.unwrap();

    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &child)["title"], "watch the tests");
    assert!(
        !row(&rows, &child)["title"]
            .as_str()
            .unwrap()
            .contains("report once"),
        "later prompt lines do not enter the name: {rows:?}"
    );
    let detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    assert_ok(&detail);
    assert_eq!(detail["result"]["title"], "watch the tests");
    assert_eq!(detail["result"]["purpose"], "watch the tests");

    let history = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&history);
    let create = history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| {
            event["type"] == "branch"
                && event["name"] == "create"
                && event["data"]["branch"] == child
        })
        .expect("the creation fact");
    assert!(
        create["data"].get("title").is_none(),
        "an absent title writes no key: {create}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v2_branch_create_reply_carries_no_title() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut v2 = Client::new_version(&server, false, 2).await;
    let created = v2
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["branch"]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let at = created["result"]["sequence"].as_u64().unwrap();
    let opened = v2
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"work","title":"ci watch"}),
        )
        .await;
    assert_ok(&opened);
    assert!(
        opened["result"]["branch"].get("title").is_none(),
        "the frozen v2 reply carries no title: {opened}"
    );
    let child = opened["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut v3 = Client::new_version(&server, false, 3).await;
    let rows = directory(&mut v3, &id).await;
    assert_eq!(row(&rows, &child)["title"], "ci watch");

    drop(v2);
    drop(v3);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_v3_client_decodes_a_titled_creation_live() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut creator = Client::new_version(&server, false, 3).await;
    let created = creator.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let mut reader = Client::new_version(&server, false, 3).await;
    assert_ok(&reader.rpc("session.attach", json!({"sessionId":id})).await);

    let child = open_line_with_title(
        &mut creator,
        &id,
        "main",
        "watch the tests\nreport once",
        "ci watch",
    )
    .await;
    let notice = loop {
        let notice = reader.notice("session.event").await;
        let event = &notice["params"]["event"];
        if event["type"] == "branch"
            && event["name"] == "create"
            && event["data"]["branch"] == child
        {
            break event.clone();
        }
    };
    let creation = legacy_branch_create(&notice);
    assert_eq!(creation.branch, child);
    assert_eq!(creation.prompt, "watch the tests\nreport once");
    assert!(matches!(
        creation.at,
        dim_agent_types::BranchCreateAt::Sequence { .. }
    ));
    assert!(matches!(
        creation.source,
        dim_agent_types::BranchSource::User { .. }
    ));
    assert!(
        notice["data"].get("title").is_none(),
        "the event data keeps the shape earlier clients decode: {notice}"
    );
    assert_eq!(
        notice["title"], "ci watch",
        "a v3 envelope carries the title: {notice}"
    );

    drop(reader);
    drop(creator);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_v3_client_decodes_a_titled_creation_in_history() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut creator = Client::new_version(&server, false, 3).await;
    let created = creator.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let child = open_line_with_title(
        &mut creator,
        &id,
        "main",
        "watch the tests\nreport once",
        "ci watch",
    )
    .await;
    drop(creator);

    let mut reader = Client::new_version(&server, false, 3).await;
    assert_ok(&reader.rpc("session.attach", json!({"sessionId":id})).await);
    let history = reader
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&history);
    let events = history["result"]["events"].as_array().unwrap();
    let creation = events
        .iter()
        .find(|event| {
            event["type"] == "branch"
                && event["name"] == "create"
                && event["data"]["branch"] == child
        })
        .unwrap_or_else(|| panic!("the creation fact: {events:?}"));
    let decoded = legacy_branch_create(creation);
    assert_eq!(decoded.branch, child);
    assert_eq!(decoded.prompt, "watch the tests\nreport once");
    assert!(matches!(
        decoded.at,
        dim_agent_types::BranchCreateAt::Sequence { .. }
    ));
    assert!(matches!(
        decoded.source,
        dim_agent_types::BranchSource::User { .. }
    ));
    assert!(
        creation["data"].get("title").is_none(),
        "history keeps the legacy data shape: {creation}"
    );
    assert_eq!(creation["title"], "ci watch", "{creation}");

    drop(reader);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_title_rpc_must_name_one_line_before_any_fact() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let at = through(&mut client, &id, "main").await;
    for title in [
        "",
        "   ",
        "a\nb",
        "a\rb",
        "a\u{0085}b",
        "a\u{2028}b",
        "a\u{2029}b",
    ] {
        let refused = client
            .rpc(
                "session.branch_create",
                json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"work","title":title}),
            )
            .await;
        assert_eq!(refused["error"]["code"], -32602, "{title:?}: {refused}");
        assert_eq!(
            refused["error"]["message"],
            "Branch title must be a single non-empty line of at most 120 characters",
            "{title:?}"
        );
    }
    let null = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"work","title":null}),
        )
        .await;
    assert_eq!(null["error"]["code"], -32602, "{null}");

    let events = chain_events(&session, "main", ..).await.unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.kind, EventKind::BranchCreate(_))),
        "a refused title writes no fact: {events:#?}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

fn bounded_title(characters: usize) -> String {
    ["中", "🙂", "a"]
        .into_iter()
        .cycle()
        .take(characters)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_create_title_is_advertised_beside_the_method() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let client = Client::new_version(&server, false, 3).await;
    let features = client.features.as_array().unwrap();
    assert!(
        features.contains(&json!("session.branch_create")),
        "{features:?}"
    );
    assert!(
        features.contains(&json!("session.branch_create.title")),
        "{features:?}"
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_title_at_the_rpc_limit_passes_and_one_more_is_refused() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let at = through(&mut client, &id, "main").await;

    let title = bounded_title(120);
    assert_eq!(title.chars().count(), 120);
    let opened = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"work","title":title.clone()}),
        )
        .await;
    assert_ok(&opened);
    let child = opened["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(opened["result"]["branch"]["title"], title.as_str());
    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &child)["title"], title.as_str());

    let refused = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"work","title":bounded_title(121)}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    assert_eq!(
        refused["error"]["message"],
        "Branch title must be a single non-empty line of at most 120 characters"
    );
    let events = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::BranchCreate(_)))
            .count(),
        1,
        "a refused title writes no fact: {events:#?}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_session_keeps_titles_and_names_untitled_lines_by_their_prompts() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let titled = open_line_with_title(
        &mut client,
        &id,
        "main",
        "watch the tests\nreport once",
        "ci watch",
    )
    .await;
    session.idle(&titled).await.unwrap();
    let untitled = open_line(&mut client, &id, "main", "watch the tests\nreport once").await;
    session.idle(&untitled).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":untitled}),
            )
            .await,
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &titled)["title"], "ci watch");
    let ended = row(&rows, &untitled);
    assert_eq!(ended["title"], "watch the tests");
    assert_eq!(ended["state"], "ended");
    assert!(
        ended["source"].is_null(),
        "an ended line's directory source stays null: {ended}"
    );
    let detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId":id,"branchId":untitled}),
        )
        .await;
    assert_ok(&detail);
    assert_eq!(detail["result"]["title"], "watch the tests");
    assert_eq!(detail["result"]["purpose"], "watch the tests");

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_restore_names_ended_lines_without_reading_their_creations() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let titled = open_line_with_title(
        &mut client,
        &id,
        "main",
        "watch the tests\nreport once",
        "ci watch",
    )
    .await;
    session.idle(&titled).await.unwrap();
    let untitled = open_line(&mut client, &id, "main", "review the queue\nsend one note").await;
    session.idle(&untitled).await.unwrap();
    for line in [&titled, &untitled] {
        assert_ok(
            &client
                .rpc(
                    "session.branch_end",
                    json!({"sessionId":id,"branchId":line}),
                )
                .await,
        );
    }

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let connection = store.connection();
    assert_eq!(
        connection
            .execute(
                "UPDATE timeline_events SET body='{}' WHERE session_id=?1 AND branch_id='main' AND kind='branch/create'",
                [id.as_str()],
            )
            .unwrap(),
        2,
        "both ended lines lose their creation body"
    );
    drop(connection);

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &titled)["title"], "ci watch");
    assert_eq!(row(&rows, &untitled)["title"], "review the queue");
    assert_eq!(row(&rows, &titled)["state"], "ended");
    assert_eq!(row(&rows, &untitled)["state"], "ended");

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_format_57_ended_line_is_named_by_its_prompt_after_upgrade() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let child = open_line(&mut client, &id, "main", "review the queue\nsend one note").await;
    session.idle(&child).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let connection = store.connection();
    assert_eq!(
        connection
            .execute(
                "UPDATE timeline_branches SET info=json_remove(info,'$.title') WHERE session_id=?1 AND branch_id=?2",
                [id.as_str(), child.as_str()],
            )
            .unwrap(),
        1
    );
    let stored: Option<String> = connection
        .query_row(
            "SELECT json_type(info,'$.title') FROM timeline_branches WHERE session_id=?1 AND branch_id=?2",
            [id.as_str(), child.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, None, "a v57 row carries no name");
    drop(connection);

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let rows = directory(&mut client, &id).await;
    let line = row(&rows, &child);
    assert_eq!(line["title"], "review the queue");
    assert_eq!(line["state"], "ended");

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_format_57_directory_keeps_names_for_open_ended_and_copied_lines() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let open = open_line_with_title(&mut client, &id, "main", "open prompt", "open watch").await;
    session.idle(&open).await.unwrap();
    let ended = open_line_with_title(&mut client, &id, "main", "ended prompt", "ended watch").await;
    session.idle(&ended).await.unwrap();
    let copied =
        open_line_with_title(&mut client, &id, "main", "copied prompt", "copied watch").await;
    session.idle(&copied).await.unwrap();
    let main_head = session.sequence("main").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":ended}),
            )
            .await,
    );
    published_head(&session, "main", main_head + 1).await;
    let at = through(&mut client, &id, "main").await;
    let forked = client
        .rpc("session.fork", json!({"sessionId":id,"at":at}))
        .await;
    assert_ok(&forked);
    let fork = forked["result"]["sessionId"].as_str().unwrap().to_owned();

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let connection = store.connection();
    connection
        .execute(
            "UPDATE timeline_branches SET info=json_remove(info,'$.title')",
            [],
        )
        .unwrap();
    let named: i64 = connection
        .query_row(
            "SELECT count(*) FROM timeline_branches WHERE json_type(info,'$.title') IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(named, 0, "a v57 directory carries no name");
    drop(connection);

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &open)["title"], "open watch");
    assert_eq!(row(&rows, &open)["state"], "open");
    assert_eq!(row(&rows, &ended)["title"], "ended watch");
    assert_eq!(row(&rows, &ended)["state"], "ended");
    let rows = directory(&mut client, &fork).await;
    for (line, title) in [
        (&open, "open watch"),
        (&ended, "ended watch"),
        (&copied, "copied watch"),
    ] {
        let line = row(&rows, line);
        assert_eq!(line["title"], title);
        assert_eq!(line["state"], "ended");
    }

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_restore_drops_legacy_rows_without_reading_their_creations() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let ended = open_line(&mut client, &id, "main", "review the queue\nsend one note").await;
    session.idle(&ended).await.unwrap();
    let failed = open_line(&mut client, &id, "main", "a line that fails\nnever opened").await;
    session.idle(&failed).await.unwrap();
    let unopened = open_line(
        &mut client,
        &id,
        &failed,
        "a child of the failed line\nnever opened",
    )
    .await;
    session.idle(&unopened).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":ended}),
            )
            .await,
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let connection = store.connection();
    connection
        .execute(
            "UPDATE timeline_branches SET info=json_remove(info,'$.title') WHERE session_id=?1",
            [id.as_str()],
        )
        .unwrap();
    let named: i64 = connection
        .query_row(
            "SELECT count(*) FROM timeline_branches WHERE session_id=?1 AND json_type(info,'$.title') IS NOT NULL",
            [id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(named, 0, "a v57 directory carries no name");
    for line in [&failed, &unopened] {
        let opening = connection
            .execute(
                "DELETE FROM timeline_events WHERE session_id=?1 AND branch_id=?2 AND kind IN ('branch/start','input/message')",
                [id.as_str(), line.as_str()],
            )
            .unwrap();
        assert!(opening > 0, "{line} held an opening before");
    }
    for (parent, line) in [
        ("main", failed.as_str()),
        (failed.as_str(), unopened.as_str()),
    ] {
        let corrupted = connection
            .execute(
                "UPDATE timeline_events SET body='{}' WHERE session_id=?1 AND branch_id=?2 AND kind='branch/create' AND instr(body,?3)>0",
                [id.as_str(), parent, line],
            )
            .unwrap();
        assert_eq!(corrupted, 1, "{line} loses its creation body");
    }
    drop(connection);

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &ended)["title"], "review the queue");
    for dropped in [&failed, &unopened] {
        assert!(
            rows.iter().all(|row| row["branchId"] != dropped.as_str()),
            "{dropped} never enters the directory: {rows:?}"
        );
    }

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        create_failed_facts(&store, &id, &failed),
        1,
        "the interrupted creation is settled once on its parent"
    );

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let rows = directory(&mut client, &id).await;
    let line = row(&rows, &ended);
    assert_eq!(line["title"], "review the queue");
    assert_eq!(line["state"], "ended");
    for dropped in [&failed, &unopened] {
        assert!(
            rows.iter().all(|row| row["branchId"] != dropped.as_str()),
            "{dropped} never enters the directory: {rows:?}"
        );
    }

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        create_failed_facts(&store, &id, &failed),
        1,
        "the second restart writes no second failed-creation fact"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_create_creation_key_returns_the_same_line_across_retry_end_and_restart() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.branch_create.creation")),
        "the creation key feature is advertised: {:?}",
        client.features
    );
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let at = through(&mut client, &id, "main").await;
    let key = "33333333-3333-4333-8333-333333333333";
    let params = json!({
        "sessionId": id,
        "parentBranchId": "main",
        "at": at,
        "prompt": "keyed work",
        "creationKey": key
    });
    let first = client.rpc("session.branch_create", params.clone()).await;
    assert_ok(&first);
    let child = first["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    let retry = client.rpc("session.branch_create", params.clone()).await;
    assert_ok(&retry);
    assert_eq!(retry["result"]["branch"]["branchId"], child);
    let conflict = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": at,
                "prompt": "different work",
                "creationKey": key
            }),
        )
        .await;
    assert_eq!(
        conflict["error"]["data"]["appError"], "branch_creation_conflict",
        "{conflict}"
    );
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId": id, "branchId": child}),
            )
            .await,
    );
    let after_end = client.rpc("session.branch_create", params.clone()).await;
    assert_ok(&after_end);
    assert_eq!(after_end["result"]["branch"]["branchId"], child);
    assert_eq!(directory(&mut client, &id).await.len(), 2);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let restored = client.rpc("session.branch_create", params).await;
    assert_ok(&restored);
    assert_eq!(restored["result"]["branch"]["branchId"], child);
    assert_eq!(directory(&mut client, &id).await.len(), 2);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_create_creation_key_recovers_children_after_parent_end_and_overlapping_calls() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();

    let at = through(&mut client, &id, "main").await;
    let parent_reply = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": at,
                "prompt": "parent work",
                "creationKey": "44444444-4444-4444-8444-444444444444"
            }),
        )
        .await;
    assert_ok(&parent_reply);
    let parent = parent_reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&parent).await.unwrap();
    let child_at = through(&mut client, &id, &parent).await;
    let child_params = json!({
        "sessionId": id,
        "parentBranchId": parent,
        "at": child_at,
        "prompt": "child work",
        "creationKey": "55555555-5555-4555-8555-555555555555"
    });
    let child_reply = client
        .rpc("session.branch_create", child_params.clone())
        .await;
    assert_ok(&child_reply);
    let child = child_reply["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId": id, "branchId": parent}),
            )
            .await,
    );
    let recovered = client
        .rpc("session.branch_create", child_params.clone())
        .await;
    assert_ok(&recovered);
    assert_eq!(recovered["result"]["branch"]["branchId"], child);
    let conflict = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": parent,
                "at": child_at,
                "prompt": "different child work",
                "creationKey": "55555555-5555-4555-8555-555555555555"
            }),
        )
        .await;
    assert_eq!(
        conflict["error"]["data"]["appError"], "branch_creation_conflict",
        "{conflict}"
    );

    let mut other = Client::new_version(&server, false, 3).await;
    let at = through(&mut client, &id, "main").await;
    let overlap = json!({
        "sessionId": id,
        "parentBranchId": "main",
        "at": at,
        "prompt": "overlapping work",
        "creationKey": "66666666-6666-4666-8666-666666666666"
    });
    let (first, second) = tokio::join!(
        client.rpc("session.branch_create", overlap.clone()),
        other.rpc("session.branch_create", overlap.clone())
    );
    assert_ok(&first);
    assert_ok(&second);
    let first_id = first["result"]["branch"]["branchId"].as_str().unwrap();
    let second_id = second["result"]["branch"]["branchId"].as_str().unwrap();
    assert_eq!(first_id, second_id, "{first} {second}");
    session.idle(first_id).await.unwrap();
    let rows = directory(&mut client, &id).await;
    assert_eq!(rows.len(), 4, "{rows:?}");
    drop(other);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_rename_updates_open_and_ended_branches_notifies_attached_clients_and_persists() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut ws = Client::new_version(&server, true, 3).await;
    let mut v2 = Client::new_version(&server, false, 2).await;

    let features = client.features.as_array().unwrap();
    assert!(
        features.contains(&json!("session.branch.rename")),
        "the feature is advertised: {features:?}"
    );

    let created = v2.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();

    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    assert_ok(&ws.rpc("session.attach", json!({"sessionId": id})).await);
    assert_ok(&v2.rpc("session.attach", json!({"sessionId": id})).await);

    let at = through(&mut client, &id, "main").await;
    let open_key = "77777777-7777-4777-8777-777777777777";
    let opened = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": at,
                "prompt": "open branch prompt\nmore details",
                "title": "initial open",
                "creationKey": open_key
            }),
        )
        .await;
    assert_ok(&opened);
    let open_branch = opened["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let open_branch_point = opened["result"]["branch"]["branchPoint"].as_u64().unwrap();
    let open_create_event = opened["result"]["branch"]["createEvent"].as_u64().unwrap();
    session.idle(&open_branch).await.unwrap();

    let ended_branch = open_line_with_title(
        &mut client,
        &id,
        "main",
        "ended branch prompt\nextra line",
        "initial ended",
    )
    .await;
    session.idle(&ended_branch).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId": id, "branchId": ended_branch}),
            )
            .await,
    );

    client.notices.clear();
    ws.notices.clear();
    v2.notices.clear();

    let renamed_open = client
        .rpc(
            "session.branch.rename",
            json!({
                "sessionId": id,
                "branchId": open_branch,
                "title": "Renamed open line"
            }),
        )
        .await;
    assert_ok(&renamed_open);
    assert_eq!(renamed_open["result"]["branchId"], open_branch);
    assert_eq!(renamed_open["result"]["parentBranchId"], "main");
    assert_eq!(renamed_open["result"]["branchPoint"], open_branch_point);
    assert_eq!(renamed_open["result"]["createEvent"], open_create_event);
    assert_eq!(renamed_open["result"]["title"], "Renamed open line");

    let renamed_ended = client
        .rpc(
            "session.branch.rename",
            json!({
                "sessionId": id,
                "branchId": ended_branch,
                "title": "Renamed ended line"
            }),
        )
        .await;
    assert_ok(&renamed_ended);
    assert_eq!(renamed_ended["result"]["branchId"], ended_branch);
    assert_eq!(renamed_ended["result"]["parentBranchId"], "main");
    assert_eq!(renamed_ended["result"]["title"], "Renamed ended line");

    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &open_branch)["title"], "Renamed open line");
    assert_eq!(row(&rows, &open_branch)["state"], "open");
    assert_eq!(row(&rows, &ended_branch)["title"], "Renamed ended line");
    assert_eq!(row(&rows, &ended_branch)["state"], "ended");

    let open_detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId": id, "branchId": open_branch}),
        )
        .await;
    assert_ok(&open_detail);
    assert_eq!(open_detail["result"]["title"], "Renamed open line");
    assert_eq!(open_detail["result"]["purpose"], "open branch prompt");

    let ended_detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId": id, "branchId": ended_branch}),
        )
        .await;
    assert_ok(&ended_detail);
    assert_eq!(ended_detail["result"]["title"], "Renamed ended line");
    assert_eq!(ended_detail["result"]["purpose"], "ended branch prompt");

    let summaries = client.rpc("session.summaries", json!({})).await;
    assert_ok(&summaries);
    let summary = summaries["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["sessionId"] == id)
        .expect("session summary present");
    assert!(summary["title"].is_null());
    assert_eq!(summary["branches"]["branchCount"], 3);
    assert_eq!(summary["branches"]["openBranchCount"], 2);
    assert_eq!(summary["branches"]["defaultBranchId"], "main");

    let events = chain_events(&session, "main", ..).await.unwrap();
    for (branch_id, original_title) in [
        (&open_branch, "initial open"),
        (&ended_branch, "initial ended"),
    ] {
        let create_event = events
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::BranchCreate(data) if data.branch == *branch_id => Some(data),
                _ => None,
            })
            .expect("historical branch/create fact present");
        assert_eq!(
            create_event.title.as_deref(),
            Some(original_title),
            "branch/create fact must remain immutable"
        );
    }

    let retry = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": at,
                "prompt": "open branch prompt\nmore details",
                "title": "initial open",
                "creationKey": open_key
            }),
        )
        .await;
    assert_ok(&retry);
    assert_eq!(retry["result"]["branch"]["branchId"], open_branch);
    assert_eq!(retry["result"]["branch"]["title"], "Renamed open line");

    async fn wait_notices(
        subscriber: &mut Client,
        id: &str,
        open_branch: &str,
        ended_branch: &str,
    ) {
        let expected = [
            json!({
                "method": "session.notice",
                "params": {
                    "sessionId": id,
                    "source": dim_agent_capabilities::timeline_tree::BRANCH_TITLE_NOTICE_SOURCE,
                    "kind": dim_agent_capabilities::timeline_tree::BRANCH_TITLE_NOTICE_KIND,
                    "data": {
                        "branchId": open_branch,
                        "title": "Renamed open line"
                    }
                }
            }),
            json!({
                "method": "session.notice",
                "params": {
                    "sessionId": id,
                    "source": dim_agent_capabilities::timeline_tree::BRANCH_TITLE_NOTICE_SOURCE,
                    "kind": dim_agent_capabilities::timeline_tree::BRANCH_TITLE_NOTICE_KIND,
                    "data": {
                        "branchId": ended_branch,
                        "title": "Renamed ended line"
                    }
                }
            }),
        ];
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let matching: Vec<_> = subscriber
                .notices
                .iter()
                .filter(|notice| {
                    notice["method"] == "session.notice"
                        && notice["params"]["source"]
                            == dim_agent_capabilities::timeline_tree::BRANCH_TITLE_NOTICE_SOURCE
                        && notice["params"]["kind"]
                            == dim_agent_capabilities::timeline_tree::BRANCH_TITLE_NOTICE_KIND
                })
                .cloned()
                .collect();
            if matching.len() >= 2 {
                assert_eq!(matching[0]["params"], expected[0]["params"]);
                assert_eq!(matching[1]["params"], expected[1]["params"]);
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "missing branch title notices: {:?}",
                subscriber.notices
            );
            let frame = subscriber
                .read_with_timeout("branch title notice", remaining)
                .await;
            subscriber.notices.push(frame);
        }
    }
    wait_notices(&mut client, &id, &open_branch, &ended_branch).await;
    wait_notices(&mut ws, &id, &open_branch, &ended_branch).await;
    let v2_ping = v2.rpc("daemon.ping", json!({})).await;
    assert_ok(&v2_ping);
    assert!(
        !v2.notices
            .iter()
            .any(|notice| notice["method"] == "session.notice"),
        "v2 client must not receive session.notice: {:?}",
        v2.notices
    );

    drop(v2);
    drop(ws);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &open_branch)["title"], "Renamed open line");
    assert_eq!(row(&rows, &open_branch)["state"], "open");
    assert_eq!(row(&rows, &ended_branch)["title"], "Renamed ended line");
    assert_eq!(row(&rows, &ended_branch)["state"], "ended");

    let open_detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId": id, "branchId": open_branch}),
        )
        .await;
    assert_ok(&open_detail);
    assert_eq!(open_detail["result"]["title"], "Renamed open line");

    let ended_detail = client
        .rpc(
            "session.branch.get",
            json!({"sessionId": id, "branchId": ended_branch}),
        )
        .await;
    assert_ok(&ended_detail);
    assert_eq!(ended_detail["result"]["title"], "Renamed ended line");

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_rename_validates_protocol_target_and_title_boundaries() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut v2 = Client::new_version(&server, false, 2).await;

    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let child = open_line_with_title(&mut client, &id, "main", "work", "start").await;
    session.idle(&child).await.unwrap();

    let v2_refused = v2
        .rpc(
            "session.branch.rename",
            json!({"sessionId": id, "branchId": child, "title": "v2 attempt"}),
        )
        .await;
    assert_eq!(v2_refused["error"]["code"], -32601, "{v2_refused}");
    assert_eq!(
        v2_refused["error"]["data"]["appError"], "unknown_method",
        "{v2_refused}"
    );
    drop(v2);

    let root_refused = client
        .rpc(
            "session.branch.rename",
            json!({"sessionId": id, "branchId": "main", "title": "root rename"}),
        )
        .await;
    assert_eq!(
        root_refused["error"]["data"]["appError"], "session_invalid_input",
        "{root_refused}"
    );

    let missing_refused = client
        .rpc(
            "session.branch.rename",
            json!({"sessionId": id, "branchId": "nonexistent", "title": "valid"}),
        )
        .await;
    assert_eq!(
        missing_refused["error"]["data"]["appError"], "session_invalid_input",
        "{missing_refused}"
    );

    let empty_branch = client
        .rpc(
            "session.branch.rename",
            json!({"sessionId": id, "branchId": "", "title": "valid"}),
        )
        .await;
    assert_eq!(empty_branch["error"]["code"], -32602, "{empty_branch}");

    for bad_title in [
        "".to_owned(),
        "   \t ".to_owned(),
        "line1\nline2".to_owned(),
        "line1\rline2".to_owned(),
        "line1\u{0085}line2".to_owned(),
        "line1\u{2028}line2".to_owned(),
        "line1\u{2029}line2".to_owned(),
        bounded_title(121),
    ] {
        let refused = client
            .rpc(
                "session.branch.rename",
                json!({"sessionId": id, "branchId": child, "title": bad_title}),
            )
            .await;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
        assert_eq!(
            refused["error"]["message"],
            "Branch title must be a single non-empty line of at most 120 characters"
        );
    }

    let exact_limit = bounded_title(120);
    let accepted = client
        .rpc(
            "session.branch.rename",
            json!({"sessionId": id, "branchId": child, "title": exact_limit.clone()}),
        )
        .await;
    assert_ok(&accepted);
    assert_eq!(accepted["result"]["title"], exact_limit.as_str());

    assert_ok(&client.rpc("session.close", json!({"sessionId": id})).await);
    let closed = client
        .rpc(
            "session.branch.rename",
            json!({"sessionId": id, "branchId": child, "title": "after close"}),
        )
        .await;
    assert_eq!(
        closed["error"]["data"]["appError"], "session_closed",
        "{closed}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_rename_reloads_an_unloaded_session_and_persists() {
    let store = Store::new();
    let mut config = store.config();
    config.idle_unload_after = std::time::Duration::from_millis(100);
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut client = Client::new_version(&server, false, 3).await;

    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let child = open_line_with_title(&mut client, &id, "main", "work", "before unload").await;
    session.idle(&child).await.unwrap();
    drop(session);

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while agent.get_session(&id).is_some() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "session did not unload while idle"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let renamed = client
        .rpc(
            "session.branch.rename",
            json!({"sessionId": id, "branchId": child, "title": "after unload"}),
        )
        .await;
    assert_ok(&renamed);
    assert_eq!(renamed["result"]["title"], "after unload");

    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &child)["title"], "after unload");

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let rows = directory(&mut client, &id).await;
    assert_eq!(row(&rows, &child)["title"], "after unload");

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_instruction_checks_only_read_enabled_sources() {
    use dim_agent_capabilities::{
        prompt::state::PromptSnapshot, prompt::testing::instruction_reads,
    };
    use dim_agent_runtime::{InstructionMode, InstructionSources, SessionConfig};
    let store = Store::new();
    let today = Arc::new(std::sync::Mutex::new("2026-12-19".to_owned()));
    let (server, agent, home) = launch_prompt_sources(&store, today).await;
    let project = store.0.join("AGENTS.md");
    let user = home.join("AGENTS.md");
    std::fs::write(&project, "DISABLED_PROJECT").unwrap();
    std::fs::write(&user, "INITIAL_USER").unwrap();
    let session = agent
        .create_session(
            SessionConfig {
                cwd: store.0.to_string_lossy().into_owned(),
                instructions: InstructionSources {
                    project_instructions: InstructionMode::Off,
                    ..Default::default()
                },
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .unwrap();
    let line = session.line("main").unwrap();
    let mut watch = session.dispatch_watch("main").unwrap();
    std::fs::write(&user, "UPDATED_USER").unwrap();
    settled("the periodic check adopted the new user rule", async {
        loop {
            let prompts = line.get::<PromptSnapshot>().unwrap();
            assert!(
                !prompts
                    .entries
                    .values()
                    .any(|entry| entry.body.contains("DISABLED_PROJECT"))
            );
            if prompts
                .entries
                .values()
                .any(|entry| entry.body.contains("UPDATED_USER"))
            {
                break;
            }
            watch.changed().await.unwrap();
        }
    })
    .await;
    assert_eq!(instruction_reads(&project), 0);
    assert!(instruction_reads(&user) >= 2);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn environment_context_off_skips_adoption_periodic_ticks_and_refresh() {
    use dim_agent_capabilities::prompt::{
        Prompt,
        sources::{DATE, ENVIRONMENT, refresh},
        state::PromptSnapshot,
    };

    let store = Store::new();
    let today = Arc::new(std::sync::Mutex::new("2026-12-19".to_owned()));
    let (server, agent, _) = launch_prompt_sources(&store, today.clone()).await;
    let mut client = Client::new_version(&server, false, 4).await;

    let default_created = client.rpc("session.create", json!({"cwd": store.0})).await;
    assert_ok(&default_created);
    let default_sid = default_created["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let default_session = agent.get_session(&default_sid).unwrap();
    let default_prompts = default_session
        .line("main")
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    assert!(
        default_prompts
            .entries
            .keys()
            .any(|(source, _)| source == ENVIRONMENT),
        "default session must adopt environment context"
    );

    let created = client
        .rpc(
            "session.create",
            json!({"cwd": store.0, "environmentContext": "off"}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&sid).unwrap();
    let line = session.line("main").unwrap();
    let initial = line.get::<PromptSnapshot>().unwrap();
    assert!(
        !initial
            .entries
            .keys()
            .any(|(source, _)| source == ENVIRONMENT),
        "environmentContext=off must skip initial adoption: {:?}",
        initial.entries.keys().collect::<Vec<_>>()
    );
    assert!(initial.entries.keys().any(|(source, _)| source == DATE));

    let mut watch = session.dispatch_watch("main").unwrap();
    *today.lock().unwrap() = "2026-12-20".to_owned();
    settled("the periodic tick adopted the new date", async {
        loop {
            let prompts = line.get::<PromptSnapshot>().unwrap();
            assert!(
                !prompts
                    .entries
                    .keys()
                    .any(|(source, _)| source == ENVIRONMENT)
            );
            if prompts
                .entries
                .values()
                .any(|entry| entry.source == DATE && entry.body == "2026-12-20")
            {
                break;
            }
            watch.changed().await.unwrap();
        }
    })
    .await;

    line.service::<Prompt>()
        .unwrap()
        .configure(refresh())
        .await
        .unwrap();

    let after_refresh = line.get::<PromptSnapshot>().unwrap();
    assert!(
        !after_refresh
            .entries
            .keys()
            .any(|(source, _)| source == ENVIRONMENT),
        "explicit refresh must not adopt environment context"
    );

    let child = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": sid,
                "parentBranchId": "main",
                "at": line.timeline().committed(),
                "prompt": "child check",
            }),
        )
        .await;
    assert_ok(&child);
    let child_id = child["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": child_id}),
            )
            .await,
    );
    let child_prompts = session
        .line(&child_id)
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    assert!(
        !child_prompts
            .entries
            .keys()
            .any(|(source, _)| source == ENVIRONMENT),
        "child branch must preserve environmentContext=off"
    );

    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_ok(&history);
    let history_text = history["result"]["events"].to_string();
    assert!(
        !history_text.contains("dim/environment/context"),
        "unexpected environment state block in history: {history_text}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_guide_off_omits_framing_for_exact_system_prompt() {
    use dim_agent_capabilities::prompt::sources::{PromptSourcesConfig, install_with_config};

    let store = Store::new();
    let home_dir = private_temp_dir("dp-guide-");
    let home = home_dir.path().to_path_buf();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install_with_prompt_capability(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
    );
    builder.session_value(Arc::new(
        dim_agent_capabilities::permission::PermissionRules::empty(),
    ));
    defaults::mock_model_hosts(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    install_with_config(
        &mut builder,
        Arc::new(|| "2026-12-20".to_owned()),
        Duration::from_secs(60),
        PromptSourcesConfig {
            base: Some(Arc::from("HOST_BASE")),
            ..Default::default()
        },
    );
    let platform = Arc::new(prompt_platform(&home));
    builder.plugin(move |_| Ok(Box::new(PromptPlatform(platform.clone()))));
    let mut config = store.config();
    config.unix_path = Some(home.join("server.sock"));
    let server = serve(builder, config).await.unwrap();
    hold_temp_dir(home_dir);
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, false, 4).await;

    for field in ["environmentContext", "inputGuide"] {
        for bad in [
            json!(null),
            json!(false),
            json!(1),
            json!("enabled"),
            json!({}),
            json!(["off"]),
        ] {
            let reply = client
                .rpc("session.create", json!({"cwd": store.0, field: bad}))
                .await;
            assert_eq!(reply["error"]["code"], -32602, "{field}={bad}: {reply}");
        }
    }

    let exact_prompt = "You are a host-controlled agent with an exact prompt.";
    let default_created = client
        .rpc(
            "session.create",
            json!({"cwd": store.0, "systemPrompt": exact_prompt}),
        )
        .await;
    assert_ok(&default_created);
    let default_sid = default_created["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    turn_on(&mut client, &default_sid, "main", "default turn").await;
    let default_system =
        super::reload::last_system(&agent.get_session(&default_sid).unwrap(), "main").await;
    assert!(
        default_system.starts_with(&format!(
            "HOST_BASE\n\n{exact_prompt}\n\n# How to read your input"
        )),
        "default session must append PromptGuide framing: {default_system:?}"
    );

    let off_created = client
        .rpc(
            "session.create",
            json!({
                "cwd": store.0,
                "systemPrompt": exact_prompt,
                "inputGuide": "off",
            }),
        )
        .await;
    assert_ok(&off_created);
    let off_sid = off_created["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    turn_on(&mut client, &off_sid, "main", "off turn").await;
    let off_system =
        super::reload::last_system(&agent.get_session(&off_sid).unwrap(), "main").await;
    assert_eq!(off_system, format!("HOST_BASE\n\n{exact_prompt}"));

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_creation_before_file_paste_image_or_plain_messages_starts_after_the_previous_batch()
{
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let source = agent.get_session(&sid).unwrap();
    turn_on(&mut client, &sid, "main", "prefix before every branch").await;

    let upload = put_attachment(&mut client, &sid, "notes.txt", "uploaded notes").await;
    let (upload_id, upload_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![
            json!({"type":"text","text":"branch after this upload"}),
            upload.clone(),
        ],
    )
    .await;
    settle(&mut client, &sid, "main").await;

    let paste = put_attachment(
        &mut client,
        &sid,
        "paste.txt",
        &"pasted line\n".repeat(4096),
    )
    .await;
    let (paste_id, paste_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![
            json!({"type":"text","text":"branch after this paste"}),
            paste.clone(),
        ],
    )
    .await;
    settle(&mut client, &sid, "main").await;

    let image = import_image(&mut client, &sid).await;
    let (image_id, image_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![json!({"type":"image","source": image})],
    )
    .await;
    settle(&mut client, &sid, "main").await;

    let (plain_id, plain_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![json!({"type":"text","text":"branch after this plain message"})],
    )
    .await;
    settle(&mut client, &sid, "main").await;

    let cases = [
        (upload_id, upload_seq, upload_seq - 2, Some(&upload)),
        (paste_id, paste_seq, paste_seq - 2, Some(&paste)),
        (image_id, image_seq, image_seq - 1, None),
        (plain_id, plain_seq, plain_seq - 1, None),
    ];
    for (id, sequence, cut, file) in cases {
        let created = client
            .rpc(
                "session.branch_create",
                json!({"sessionId":sid,"parentBranchId":"main","at":sequence - 1,"prompt":"open after the batch"}),
            )
            .await;
        assert_ok(&created);
        assert_eq!(
            created["result"]["branch"]["branchPoint"], cut,
            "the branch starts at {cut}: {created}"
        );
        let child = created["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned();
        settle(&mut client, &sid, &child).await;
        assert_branch_excludes(
            &chain_events(&source, &child, ..).await.unwrap(),
            &id,
            file,
            "prefix before every branch",
        );
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_creation_from_an_inherited_file_or_plain_message_uses_the_parent_branch() {
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let source = agent.get_session(&sid).unwrap();
    turn_on(
        &mut client,
        &sid,
        "main",
        "prefix before the inherited cuts",
    )
    .await;
    let upload = put_attachment(&mut client, &sid, "notes.txt", "uploaded notes").await;
    let (upload_id, upload_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![
            json!({"type":"text","text":"inherited upload"}),
            upload.clone(),
        ],
    )
    .await;
    settle(&mut client, &sid, "main").await;
    let (plain_id, plain_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![json!({"type":"text","text":"inherited plain message"})],
    )
    .await;
    settle(&mut client, &sid, "main").await;

    let head = through(&mut client, &sid, "main").await;
    let default_child = open_line_at(&mut client, &sid, "main", head, "inherit both").await;
    settle(&mut client, &sid, &default_child).await;
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":sid,"branchId":default_child}),
            )
            .await,
    );

    let cases = [
        (upload_id, upload_seq, upload_seq - 2, Some(&upload)),
        (plain_id, plain_seq, plain_seq - 1, None),
    ];
    for (id, sequence, cut, file) in cases {
        let created = client
            .rpc(
                "session.branch_create",
                json!({"sessionId":sid,"parentBranchId":"main","at":sequence - 1,"prompt":"open from the inherited message"}),
            )
            .await;
        assert_ok(&created);
        assert_eq!(
            created["result"]["branch"]["branchPoint"], cut,
            "the inherited cut starts at {cut}: {created}"
        );
        let child = created["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned();
        settle(&mut client, &sid, &child).await;
        assert_branch_excludes(
            &chain_events(&source, &child, ..).await.unwrap(),
            &id,
            file,
            "prefix before the inherited cuts",
        );
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_creation_key_retries_resolve_the_attachment_cut_before_lookup() {
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    turn_on(&mut client, &sid, "main", "prefix before the keyed cuts").await;
    let upload = put_attachment(&mut client, &sid, "notes.txt", "uploaded notes").await;
    let (_, sequence) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![
            json!({"type":"text","text":"keyed attachment message"}),
            upload,
        ],
    )
    .await;
    settle(&mut client, &sid, "main").await;
    let (raw, cut) = (sequence - 1, sequence - 2);

    let key = "11111111-1111-4111-8111-111111111111";
    let params = json!({
        "sessionId": sid, "parentBranchId": "main", "at": raw,
        "prompt": "keyed from the file message", "creationKey": key
    });
    let first = client.rpc("session.branch_create", params.clone()).await;
    assert_ok(&first);
    assert_eq!(first["result"]["branch"]["branchPoint"], cut, "{first}");
    let line = first["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    settle(&mut client, &sid, &line).await;

    let retry = client.rpc("session.branch_create", params.clone()).await;
    assert_ok(&retry);
    assert_eq!(retry["result"]["branch"]["branchId"], line);
    let conflict = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": sid, "parentBranchId": "main", "at": sequence,
                "prompt": "keyed from the file message", "creationKey": key
            }),
        )
        .await;
    assert_eq!(
        conflict["error"]["data"]["appError"], "branch_creation_conflict",
        "{conflict}"
    );

    let (_, plain_sequence) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![json!({"type":"text","text":"a plain keyed message"})],
    )
    .await;
    settle(&mut client, &sid, "main").await;
    let plain_raw = plain_sequence - 1;
    let plain_key = "44444444-4444-4444-8444-444444444444";
    let plain_params = json!({
        "sessionId": sid, "parentBranchId": "main", "at": plain_raw,
        "prompt": "keyed before the upgrade", "creationKey": plain_key
    });
    let plain = client
        .rpc("session.branch_create", plain_params.clone())
        .await;
    assert_ok(&plain);
    assert_eq!(
        plain["result"]["branch"]["branchPoint"], plain_raw,
        "{plain}"
    );
    let plain_line = plain["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    settle(&mut client, &sid, &plain_line).await;
    let plain_retry = client.rpc("session.branch_create", plain_params).await;
    assert_ok(&plain_retry);
    assert_eq!(plain_retry["result"]["branch"]["branchId"], plain_line);

    let old_key = "22222222-2222-4222-8222-222222222222";
    let old = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": sid, "parentBranchId": "main", "at": cut,
                "prompt": "recorded before the upgrade", "creationKey": old_key
            }),
        )
        .await;
    assert_ok(&old);
    let old_line = old["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    settle(&mut client, &sid, &old_line).await;
    let old_retry = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": sid, "parentBranchId": "main", "at": raw,
                "prompt": "recorded before the upgrade", "creationKey": old_key
            }),
        )
        .await;
    assert_ok(&old_retry);
    assert_eq!(old_retry["result"]["branch"]["branchId"], old_line);

    let head = through(&mut client, &sid, "main").await;
    let parent = open_line_at(&mut client, &sid, "main", head, "parent with a file").await;
    settle(&mut client, &sid, &parent).await;
    let parent_upload = put_attachment(&mut client, &sid, "notes.txt", "uploaded notes").await;
    let (_, parent_sequence) = submit_blocks(
        &mut client,
        &sid,
        &parent,
        vec![
            json!({"type":"text","text":"attachment on the parent line"}),
            parent_upload,
        ],
    )
    .await;
    settle(&mut client, &sid, &parent).await;
    let parent_key = "33333333-3333-4333-8333-333333333333";
    let parent_params = json!({
        "sessionId": sid, "parentBranchId": parent, "at": parent_sequence - 1,
        "prompt": "child of the file message", "creationKey": parent_key
    });
    let child = client
        .rpc("session.branch_create", parent_params.clone())
        .await;
    assert_ok(&child);
    assert_eq!(
        child["result"]["branch"]["branchPoint"],
        parent_sequence - 2,
        "{child}"
    );
    let child_line = child["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    settle(&mut client, &sid, &child_line).await;
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId": sid, "branchId": parent}),
            )
            .await,
    );
    let after_end = client.rpc("session.branch_create", parent_params).await;
    assert_ok(&after_end);
    assert_eq!(after_end["result"]["branch"]["branchId"], child_line);

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = attachment_server(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let restored = client.rpc("session.branch_create", params).await;
    assert_ok(&restored);
    assert_eq!(restored["result"]["branch"]["branchId"], line);
    let created_lines: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM timeline_events WHERE session_id=?1 AND branch_id='main' AND kind='branch/create'",
            [&sid],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(created_lines, 4, "the retries create no fifth line");
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_creation_inside_another_batch_keeps_the_existing_refusal() {
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(), "tools": ["wait", "branch"],
                "permissionPolicy": {"allowedTools": ["wait", "branch"]}
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    turn_on(&mut client, &sid, "main", "prefix before the held turn").await;
    let source = agent.get_session(&sid).unwrap();
    let (message, companion) = rewritten_queue_batch(
        &mut client,
        &sid,
        "main",
        "tool:wait {\"millis\":60000}",
        async {},
    )
    .await;
    let events = chain_events(&source, "main", ..).await.unwrap();
    let event = |sequence| {
        events
            .iter()
            .find(|event| event.sequence == sequence)
            .unwrap()
    };
    assert!(matches!(
        &event(companion).kind,
        EventKind::Extension(extension) if extension.key() == "attachments/referenced"
    ));
    assert!(matches!(
        &event(companion + 1).kind,
        EventKind::InputMessage(_)
    ));
    for (position, named) in [(message, message), (companion, message)] {
        let refused = client
            .rpc(
                "session.branch_create",
                json!({"sessionId":sid,"parentBranchId":"main","at":position,"prompt":"inside a batch"}),
            )
            .await;
        assert_eq!(refused["error"]["code"], -32000, "{refused}");
        assert_eq!(
            refused["error"]["data"]["appError"], "session_invalid_input",
            "{refused}"
        );
        assert!(
            refused["error"]["message"].as_str().is_some_and(
                |error| error.contains(&format!("sequence {named} is inside an atomic batch"))
            ),
            "{refused}"
        );
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[path = "static_history.rs"]
mod static_history;
