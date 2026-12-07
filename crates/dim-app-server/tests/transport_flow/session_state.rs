//! Active turn identity on `session.state` and `session.attach` (#2290): the
//! raw frames a late client reads, the stopping window, branch end, and the
//! frozen v1/v2 projections.
use super::*;
use dim_agent_runtime::{Session, SessionLines};
use tokio::sync::Notify;

/// `hold` waits for the flow's release and ignores cancellation, so a turn
/// stays open through a stop or a branch end until the flow lets it settle.
#[derive(Clone, Default)]
struct HeldTool {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}
impl HeldTool {
    async fn wait_entered(&self) {
        settled("the held tool starts", self.entered.notified()).await;
    }
    fn release(&self) {
        self.release.notify_one();
    }
}
impl ToolDriver for HeldTool {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = MockTools.definitions();
        definitions.push(ToolDefinition {
            risk: Some("session".into()),
            ..dim_agent_capabilities::tool_registry::definition(
                "hold",
                "Hold until the flow releases it",
                json!({"type":"object","additionalProperties":false,"properties":{}}),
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
        if call.name != "hold" {
            return MockTools.execute(call, context, cancel);
        }
        let entered = self.entered.clone();
        let release = self.release.clone();
        Box::pin(async move {
            entered.notify_one();
            release.notified().await;
            Ok(ToolResult::text("Held"))
        })
    }
}

fn held_session() -> Value {
    json!({
        "cwd": std::env::temp_dir(),
        "tools": ["branch", "wait", "hold"],
        "permissionPolicy": {"preset": "full-access"}
    })
}

async fn rest_point(client: &mut Client, session: &str, branch: &str) -> u64 {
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
    let at = rest_point(client, session, parent).await;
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

async fn switch(client: &mut Client, session: &str, branch: &str) {
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":session,"branchId":branch}),
            )
            .await,
    );
}

/// The line's next state notice reporting `running`, with earlier notices
/// left for their own assertions.
async fn running_notice(client: &mut Client, branch: &str, running: bool) -> Value {
    settled("the line's state notice", async {
        loop {
            let notice = client.notice("session.state").await;
            if notice["params"]["branchId"] == json!(branch)
                && notice["params"]["running"] == json!(running)
            {
                return notice;
            }
        }
    })
    .await
}

async fn stopping_notice(client: &mut Client, branch: &str) -> Value {
    settled("the line reports that it is stopping", async {
        loop {
            let notice = client.notice("session.state").await;
            if notice["params"]["branchId"] == json!(branch)
                && notice["params"]["stopping"] == json!(true)
            {
                return notice;
            }
        }
    })
    .await
}

/// The first state notice of every line a fresh attachment has: one per
/// branch, the reply's own read arriving beside the reply.
async fn first_states(
    client: &mut Client,
    lines: usize,
) -> std::collections::BTreeMap<String, Value> {
    settled("the first state notice of every line", async {
        let mut seen = std::collections::BTreeMap::new();
        while seen.len() < lines {
            let notice = client.notice("session.state").await;
            seen.insert(
                notice["params"]["branchId"].as_str().unwrap().to_owned(),
                notice["params"].clone(),
            );
        }
        seen
    })
    .await
}

/// The `data.turn_id` of the branch's next `turn/end`, as the raw frame
/// carries it.
async fn turn_end(client: &mut Client, branch: &str) -> String {
    settled("the turn's end", async {
        loop {
            let notice = client.notice("session.event").await;
            let event = &notice["params"]["event"];
            if notice["params"]["branchId"] == json!(branch)
                && event["type"] == json!("turn")
                && event["name"] == json!("end")
            {
                return event["data"]["turn_id"].as_str().unwrap().to_owned();
            }
        }
    })
    .await
}

fn keys(params: &Value) -> Vec<&str> {
    let mut keys: Vec<_> = params
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

/// The default line is a non-root branch with a running turn: a client that
/// attaches after `turn/start` reads the same identity in the reply and in
/// the line's first state notice, the idle root carries none, and the turn's
/// end names that identity exactly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_and_the_first_state_notice_name_the_active_turn() {
    let held = HeldTool::default();
    let (server, agent) = launch_with_agent(Arc::new(held.clone()), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", held_session()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    switch(&mut client, &id, &b).await;

    client.notices.clear();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":b,"text":"tool:hold {}"}),
            )
            .await,
    );
    held.wait_entered().await;
    let active = running_notice(&mut client, &b, true).await;
    let turn = active["params"]["turnId"]
        .as_str()
        .expect("a running line names its turn")
        .to_owned();
    assert_eq!(active["params"]["stopping"], json!(false));

    let mut late = Client::new_version(&server, false, 3).await;
    let attached = late.rpc("session.attach", json!({"sessionId":id})).await;
    assert_ok(&attached);
    assert_eq!(attached["result"]["defaultBranch"]["branchId"], json!(b));
    assert_eq!(attached["result"]["running"], json!(true));
    assert_eq!(attached["result"]["turnId"], json!(turn));

    let states = first_states(&mut late, 2).await;
    assert_eq!(states["main"]["running"], json!(false));
    assert!(
        states["main"].get("turnId").is_none(),
        "an idle root keeps no identity: {:?}",
        states["main"]
    );
    assert_eq!(states[&b]["turnId"], json!(turn));

    held.release();
    assert_eq!(turn_end(&mut late, &b).await, turn);
    let idle = running_notice(&mut late, &b, false).await;
    assert!(
        idle["params"].get("turnId").is_none(),
        "an idle line drops the key: {:?}",
        idle["params"]
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A line held in `stopping` reports the interrupted turn's identity in its
/// state notice and in a new attachment, and ending the line leaves a state
/// notice without one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopping_line_keeps_its_turn_until_the_end_clears_it() {
    let held = HeldTool::default();
    let (server, agent) = launch_with_agent(Arc::new(held.clone()), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", held_session()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let b = open_line(&mut client, &id, "main", "b").await;
    session.idle(&b).await.unwrap();
    switch(&mut client, &id, &b).await;

    client.notices.clear();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":b,"text":"tool:hold {}"}),
            )
            .await,
    );
    held.wait_entered().await;
    let active = running_notice(&mut client, &b, true).await;
    let turn = active["params"]["turnId"].as_str().unwrap().to_owned();

    client.notices.clear();
    let stop = tokio::spawn({
        let session: Session = session.clone();
        let b = b.clone();
        async move { session.stop(&b, "stop while held".into()).await }
    });
    let stopping = stopping_notice(&mut client, &b).await;
    assert_eq!(stopping["params"]["turnId"], json!(turn));
    assert_eq!(stopping["params"]["running"], json!(true));

    let mut late = Client::new_version(&server, false, 3).await;
    let attached = late.rpc("session.attach", json!({"sessionId":id})).await;
    assert_ok(&attached);
    assert_eq!(attached["result"]["running"], json!(true));
    assert_eq!(attached["result"]["turnId"], json!(turn));
    let states = first_states(&mut late, 2).await;
    assert_eq!(states[&b]["stopping"], json!(true));
    assert_eq!(states[&b]["turnId"], json!(turn));

    client.notices.clear();
    held.release();
    stop.await.unwrap().unwrap();
    let idle = running_notice(&mut client, &b, false).await;
    assert!(
        idle["params"].get("turnId").is_none(),
        "the interrupted turn takes its identity with it: {:?}",
        idle["params"]
    );

    switch(&mut client, &id, "main").await;
    client.notices.clear();
    assert_ok(
        &client
            .rpc("session.branch_end", json!({"sessionId":id,"branchId":b}))
            .await,
    );
    let ended = running_notice(&mut client, &b, false).await;
    assert!(
        ended["params"].get("turnId").is_none(),
        "an ended line carries no identity: {:?}",
        ended["params"]
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// Two turns in a row, each after the line returned to idle, report their own
/// identities: the second state notice names the second turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adjacent_turns_report_their_own_identities() {
    let held = HeldTool::default();
    let (server, _) = launch_with_agent(Arc::new(held.clone()), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", held_session()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);

    let mut turn = String::new();
    for round in 0..2 {
        client.notices.clear();
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":"main","text":"tool:hold {}"}),
                )
                .await,
        );
        held.wait_entered().await;
        let active = running_notice(&mut client, "main", true).await;
        let current = active["params"]["turnId"]
            .as_str()
            .expect("each turn names itself")
            .to_owned();
        if round == 1 {
            assert_ne!(current, turn, "the second turn has its own identity");
        }
        turn = current;

        client.notices.clear();
        held.release();
        let ended = loop {
            let notice = client.notice("session.event").await;
            let event = &notice["params"]["event"];
            if event["type"] == json!("turn")
                && event["name"] == json!("end")
                && event["data"]["turn_id"] == json!(turn)
            {
                break event["data"]["turn_id"].as_str().unwrap().to_owned();
            }
        };
        assert_eq!(ended, turn);
        let idle = running_notice(&mut client, "main", false).await;
        assert!(
            idle["params"].get("turnId").is_none(),
            "an idle line drops the key: {:?}",
            idle["params"]
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

/// The v1 and v2 projections keep the exact keys they had: an active turn
/// adds nothing to either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frozen_state_projections_keep_their_keys_during_a_turn() {
    let held = HeldTool::default();
    let (server, _) = launch_with_agent(Arc::new(held.clone()), ServerConfig::default()).await;
    let mut v1 = Client::new_version(&server, false, 1).await;
    let created = v1.rpc("session.create", held_session()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(&v1.rpc("session.attach", json!({"sessionId":id})).await);
    let mut v2 = Client::new_version(&server, false, 2).await;
    assert_ok(&v2.rpc("session.attach", json!({"sessionId":id})).await);
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    v1.notices.clear();
    v2.notices.clear();

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"tool:hold {}"}),
            )
            .await,
    );
    held.wait_entered().await;
    assert_eq!(
        running_notice(&mut client, "main", true).await["params"]["running"],
        json!(true)
    );

    let running = v1.notice("session.state").await;
    assert_eq!(
        keys(&running["params"]),
        ["running", "sessionId", "stopping"],
        "v1 keeps its state shape: {running}"
    );
    let running = v2.notice("session.state").await;
    assert_eq!(
        keys(&running["params"]),
        ["branchId", "running", "sessionId", "stopping"],
        "v2 keeps its state shape: {running}"
    );

    for legacy in [&mut v1, &mut v2] {
        let attached = legacy.rpc("session.attach", json!({"sessionId":id})).await;
        assert_ok(&attached);
        assert!(
            attached["result"].get("turnId").is_none(),
            "a frozen attach reply names no turn: {attached}"
        );
    }

    held.release();
    let idle = loop {
        let notice = v1.notice("session.state").await;
        if notice["params"]["running"] == json!(false) {
            break notice;
        }
    };
    assert_eq!(
        keys(&idle["params"]),
        ["running", "sessionId", "stopping"],
        "v1 keeps its idle shape: {idle}"
    );
    let idle = loop {
        let notice = v2.notice("session.state").await;
        if notice["params"]["running"] == json!(false) {
            break notice;
        }
    };
    assert_eq!(
        keys(&idle["params"]),
        ["branchId", "running", "sessionId", "stopping"],
        "v2 keeps its idle shape: {idle}"
    );
    server.shutdown();
    server.join().await.unwrap();
}
