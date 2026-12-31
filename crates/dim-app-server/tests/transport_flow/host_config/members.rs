use super::instructions::{
    files, instruction_updates, refresh_main, rule_revoked, set_project_mode, turn_messages,
};
use super::*;
use dim_agent_capabilities::prompt::sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS};
use dim_agent_capabilities::prompt::testing::{
    hold_first_preparation, hold_host_restore, hold_member_order, hold_member_seed,
    hold_read_after_check, instruction_reads,
};
use dim_agent_types::{CollaborationDeliveredData, CollaborationDelivery};

fn request_session(request: &ModelRequest) -> Option<&str> {
    request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.session_id.as_deref())
}

fn body_for(model: &Recorder, session: &str) -> String {
    let requests = model.requests.lock().unwrap();
    let request = requests
        .iter()
        .rev()
        .find(|request| request_session(request) == Some(session))
        .unwrap_or_else(|| panic!("no model request for {session}"));
    serde_json::to_string(&request.messages).unwrap()
}

pub(super) async fn create_leader(
    client: &mut Client,
    cwd: &Path,
    project: Option<&str>,
    user: Option<&str>,
) -> String {
    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": provider,
                    "displayName": "Fixture",
                    "connection": {
                        "driverKind": "openai-compatible",
                        "baseUrl": "http://127.0.0.1:9/v1",
                        "auth": {"type": "anonymous"}
                    },
                    "models": [{
                        "modelId": "alpha",
                        "displayName": "alpha",
                        "status": "active",
                        "capabilities": dim_agent_types::CatalogCapabilities::with_limits(32000, 2048)
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    let selected = client
        .rpc(
            "provider.select",
            json!({"providerId": provider, "modelId": "alpha"}),
        )
        .await;
    if let Some(error) = selected.get("error") {
        assert_eq!(
            error["data"]["appError"], "provider_conflict",
            "the first leader selects the fixture model: {selected}"
        );
    }
    let mut params = json!({
        "cwd": cwd,
        "tools": ["agent"],
        "permissionPolicy": {"preset": "read-only", "allowedTools": ["read", "agent"]},
        "systemPrompt": "MEMBER_HOST"
    });
    if let Some(mode) = project {
        params["projectInstructions"] = json!(mode);
    }
    if let Some(mode) = user {
        params["userInstructions"] = json!(mode);
    }
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    created["result"]["sessionId"].as_str().unwrap().to_owned()
}

pub(super) async fn delegate(
    client: &mut Client,
    server: &RunningServer,
    model: &Recorder,
    leader: &str,
    prompt: &str,
) -> (String, String) {
    let agent = create_member_agent(client).await;
    delegate_as(client, server, model, leader, prompt, agent).await
}

pub(super) async fn delegate_default(
    client: &mut Client,
    server: &RunningServer,
    model: &Recorder,
    leader: &str,
    prompt: &str,
) -> (String, String) {
    let listed = client.rpc("agent.list", json!({})).await;
    assert_ok(&listed);
    let agent = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["default"].as_bool() == Some(true))
        .and_then(|agent| agent["agentId"].as_str())
        .unwrap()
        .to_owned();
    delegate_as(client, server, model, leader, prompt, agent).await
}

async fn delegate_as(
    client: &mut Client,
    server: &RunningServer,
    model: &Recorder,
    leader: &str,
    prompt: &str,
    agent: String,
) -> (String, String) {
    let request = json!({"action": "request", "agentId": agent, "prompt": prompt});
    let start = model.requests.lock().unwrap().len();
    let session = server.agent().unwrap().get_session(leader).unwrap();
    let deliveries = || async {
        chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .filter(|event| matches!(&event.kind, EventKind::CollaborationDelivered(_)))
            .count()
    };
    let before = deliveries().await;
    deletion::turn(client, leader, &format!("tool:agent {request}")).await;
    let events = chain_events(&session, "main", ..).await.unwrap();
    let deliveries_after = events
        .iter()
        .filter(|event| matches!(&event.kind, EventKind::CollaborationDelivered(_)))
        .count();
    if deliveries_after == before {
        let tail: Vec<_> = events.iter().rev().take(8).cloned().collect();
        panic!(
            "the leader wrote no delivery for {}; events={}",
            request["prompt"],
            serde_json::to_string(&tail).unwrap()
        );
    }
    let delivery = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::CollaborationDelivered(CollaborationDeliveredData { delivery, .. }) => {
                Some(delivery)
            }
            _ => None,
        })
        .expect("the leader delivered the request to a member");
    let CollaborationDelivery::Ok {
        agent_id,
        session_id,
        ..
    } = delivery
    else {
        panic!("the member request failed: {delivery:?}");
    };
    let (agent_id, member_id) = (agent_id.clone(), session_id.clone());
    settled("the member made a model request", async {
        loop {
            if model.requests.lock().unwrap()[start..]
                .iter()
                .any(|request| request_session(request) == Some(member_id.as_str()))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    wait_report(client, leader, &member_id).await;
    (agent_id, member_id)
}

pub(super) async fn effective(client: &mut Client, session: &str) -> (String, String) {
    let reply = client.rpc(GET, json!({"sessionId": session})).await;
    assert_ok(&reply);
    (
        reply["result"]["projectInstructions"]
            .as_str()
            .unwrap()
            .to_owned(),
        reply["result"]["userInstructions"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
}

async fn create_member_agent(client: &mut Client) -> String {
    let profile = json!({
        "name": format!("member-{}", uuid::Uuid::new_v4()),
        "description": "fixture",
        "systemPrompt": "work",
        "tools": []
    });
    let created = client
        .rpc("agent.create", json!({"profile": profile}))
        .await;
    assert_ok(&created);
    created["result"]["agentId"].as_str().unwrap().to_owned()
}

pub(super) async fn history_text(client: &mut Client, session: &str) -> String {
    let reply = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&reply);
    serde_json::to_string(&reply["result"]).unwrap()
}

async fn report_received(client: &mut Client, leader: &str, member: &str) -> bool {
    let reply = client
        .rpc(
            "session.history",
            json!({"sessionId":leader,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&reply);
    reply["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| {
            event["type"] == "input"
                && event["name"] == "message"
                && event["data"]["blocks"].as_array().is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block["text"].as_str().is_some_and(|text| {
                            text.contains("dim-agent-report") && text.contains(member)
                        })
                    })
                })
        })
}

async fn wait_report(client: &mut Client, leader: &str, member: &str) {
    settled("the member report reached the leader", async {
        loop {
            if report_received(client, leader, member).await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": leader, "branchId": "main"}),
            )
            .await,
    );
}

async fn wait_until_unloaded(server: &RunningServer, session: &str) {
    tokio::time::timeout(FLOW_GUARD, async {
        while server.has_session_slot(session) {
            server.unload_idle_sessions().await;
            if !server.has_session_slot(session) {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("session {session} must unload while idle"));
}

async fn unload_member(client: &mut Client, server: &RunningServer, leader: &str, member: &str) {
    wait_until_unloaded(server, member).await;
    assert!(
        !server.has_session_slot(member),
        "the member is unloaded before the parent disables"
    );
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": leader}))
            .await,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_creation_follows_the_parent_switches() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    let reads = || (instruction_reads(&project), instruction_reads(&user));
    let work = root.join("work");

    let on = create_leader(&mut client, &work, None, None).await;
    let warm = turn_messages(&mut client, &model, &on, "main", "warm").await;
    assert!(warm.contains("PROJECT_RULE_2986") && warm.contains("USER_RULE_2986"));
    let before = reads();
    let (_, member) = delegate(&mut client, &server, &model, &on, "both on").await;
    let body = body_for(&model, &member);
    assert!(
        body.contains("PROJECT_RULE_2986") && body.contains("USER_RULE_2986"),
        "{body}"
    );
    assert_eq!(reads(), (before.0 + 1, before.1 + 1));
    assert_eq!(
        effective(&mut client, &member).await,
        ("auto".into(), "auto".into())
    );

    let partial = create_leader(&mut client, &work, Some("off"), None).await;
    turn_messages(&mut client, &model, &partial, "main", "warm").await;
    let before = reads();
    let (_, member) = delegate(&mut client, &server, &model, &partial, "project off").await;
    let body = body_for(&model, &member);
    assert!(!body.contains("PROJECT_RULE_2986"), "{body}");
    assert!(body.contains("USER_RULE_2986"), "{body}");
    assert_eq!(
        reads(),
        (before.0, before.1 + 1),
        "a member reads only the source its parent kept on"
    );
    assert_eq!(
        effective(&mut client, &member).await,
        ("off".into(), "auto".into())
    );

    let off = create_leader(&mut client, &work, Some("off"), Some("off")).await;
    turn_messages(&mut client, &model, &off, "main", "warm").await;
    let before = reads();
    let (_, member) = delegate(&mut client, &server, &model, &off, "both off").await;
    let body = body_for(&model, &member);
    assert!(
        !body.contains("PROJECT_RULE_2986") && !body.contains("USER_RULE_2986"),
        "{body}"
    );
    assert_eq!(reads(), before);
    assert_eq!(
        effective(&mut client, &member).await,
        ("off".into(), "off".into())
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_in_place_disable_reaches_an_idle_member() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));

    let before = instruction_reads(&project);
    set_project_mode(&mut client, &lead, "off").await;
    assert_eq!(
        effective(&mut client, &member).await,
        ("off".into(), "auto".into())
    );
    refresh_main(&mut client, &member).await;
    let body = turn_messages(&mut client, &model, &member, "main", "after off").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert!(body.contains("USER_RULE_2986"), "{body}");
    assert_eq!(
        instruction_reads(&project),
        before,
        "a disabled source is never read again"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_in_place_disable_keeps_a_running_member_turn() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));

    let mut hold = hold_first_preparation(&member, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId": member, "branchId": "main", "text": "next"}),
        )
        .await;
    settled("the member turn reached preparation", hold.arrived()).await;
    settled(
        "the parent disabled while the member turn was held",
        set_project_mode(&mut client, &lead, "off"),
    )
    .await;
    hold.release();
    assert_ok(&client.response(submit).await);
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": member, "branchId": "main"}),
            )
            .await,
    );
    let running = body_for(&model, &member);
    assert!(
        running.contains("PROJECT_RULE_2986"),
        "the turn that started before the disable keeps the rule: {running}"
    );
    assert!(!rule_revoked(&running, PROJECT_INSTRUCTIONS), "{running}");

    let before = instruction_reads(&project);
    let after = turn_messages(&mut client, &model, &member, "main", "after off").await;
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS), "{after}");
    assert_eq!(instruction_reads(&project), before);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_in_place_disable_reaches_an_unloaded_member() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));
    unload_member(&mut client, &server, &lead, &member).await;

    let before = instruction_reads(&project);
    set_project_mode(&mut client, &lead, "off").await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": member}))
            .await,
    );
    let body = turn_messages(&mut client, &model, &member, "main", "after off").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert!(body.contains("USER_RULE_2986"), "{body}");
    assert_eq!(
        instruction_reads(&project),
        before,
        "an unloaded member keeps the parent's switch"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_disable_during_member_open_reaches_its_first_turn() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));
    unload_member(&mut client, &server, &lead, &member).await;

    let mut held = hold_member_seed(&member);
    let attach = client
        .send("session.attach", json!({"sessionId":member}))
        .await;
    settled("the member seeded before register", held.arrived()).await;
    let before = instruction_reads(&project);
    set_project_mode(&mut client, &lead, "off").await;
    held.release();
    assert_ok(&client.response(attach).await);
    let body = turn_messages(&mut client, &model, &member, "main", "after off").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert_eq!(
        body.matches("PROJECT_RULE_2986").count(),
        1,
        "the reopened member must not append a second project rule: {body}"
    );
    assert_eq!(
        instruction_reads(&project),
        before,
        "a member opening during the parent disable reads nothing"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_can_disable_a_source_for_itself_only() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, first) = delegate(&mut client, &server, &model, &lead, "one").await;
    let (_, second) = delegate(&mut client, &server, &model, &lead, "two").await;
    assert_ne!(first, second);
    assert!(body_for(&model, &first).contains("PROJECT_RULE_2986"));
    assert!(body_for(&model, &second).contains("PROJECT_RULE_2986"));

    set_project_mode(&mut client, &first, "off").await;
    assert_eq!(
        effective(&mut client, &first).await,
        ("off".into(), "auto".into())
    );
    assert_eq!(
        effective(&mut client, &second).await,
        ("auto".into(), "auto".into())
    );
    let before = instruction_reads(&project);
    let own = turn_messages(&mut client, &model, &first, "main", "own off").await;
    assert!(rule_revoked(&own, PROJECT_INSTRUCTIONS), "{own}");
    assert_eq!(instruction_reads(&project), before);
    let sibling = turn_messages(&mut client, &model, &second, "main", "sibling").await;
    assert!(sibling.contains("PROJECT_RULE_2986"), "{sibling}");
    assert!(!rule_revoked(&sibling, PROJECT_INSTRUCTIONS), "{sibling}");
    assert_eq!(
        effective(&mut client, &lead).await,
        ("auto".into(), "auto".into())
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_records_its_own_off_while_the_parent_is_off() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (_project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    set_project_mode(&mut client, &lead, "off").await;

    let version = current_version(&mut client, &member).await;
    set_project_mode(&mut client, &member, "off").await;
    let own_off = current_version(&mut client, &member).await;
    assert!(own_off > version, "the member records its own off");
    set_project_mode(&mut client, &member, "off").await;
    assert_eq!(
        current_version(&mut client, &member).await,
        own_off,
        "resending the effective mode writes nothing"
    );
    let reopened = client
        .rpc(
            UPDATE,
            json!({"sessionId":member,"expectedVersion":own_off,"projectInstructions":"auto"}),
        )
        .await;
    assert!(
        reopened.get("error").is_some(),
        "an inherited off source cannot be reopened: {reopened}"
    );
    set_project_mode(&mut client, &lead, "auto").await;
    assert_eq!(
        effective(&mut client, &member).await,
        ("off".into(), "auto".into())
    );
    let before = instruction_reads(&_project);
    let body = turn_messages(&mut client, &model, &member, "main", "still own off").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert_eq!(instruction_reads(&_project), before);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shared_project_and_user_file_follows_the_inherited_project_switch() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let shared = root.join("user/AGENTS.md");
    std::fs::write(&shared, "SHARED_RULE_2986").unwrap();
    let cwd = root.join("user");
    let lead = create_leader(&mut client, &cwd, None, None).await;
    let warm = turn_messages(&mut client, &model, &lead, "main", "warm").await;
    assert!(warm.contains("SHARED_RULE_2986"), "{warm}");
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("SHARED_RULE_2986"));

    set_project_mode(&mut client, &lead, "off").await;
    let before = instruction_reads(&shared);
    refresh_main(&mut client, &member).await;
    assert!(
        instruction_reads(&shared) > before,
        "the user source reads it"
    );
    let body = turn_messages(&mut client, &model, &member, "main", "user only").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert!(body.contains("SHARED_RULE_2986"), "{body}");

    let version = current_version(&mut client, &lead).await;
    let changed = client
        .rpc(
            UPDATE,
            json!({"sessionId":lead,"expectedVersion":version,"userInstructions":"off"}),
        )
        .await;
    assert_ok(&changed);
    let before = instruction_reads(&shared);
    let body = turn_messages(&mut client, &model, &member, "main", "both off").await;
    assert!(rule_revoked(&body, USER_INSTRUCTIONS), "{body}");
    assert_eq!(instruction_reads(&shared), before);

    server.shutdown();
    server.join().await.unwrap();
}

async fn current_version(client: &mut Client, session: &str) -> u64 {
    let reply = client.rpc(GET, json!({"sessionId": session})).await;
    assert_ok(&reply);
    reply["result"]["version"].as_u64().unwrap()
}

async fn restarted_member_keeps_switch(postgres: Option<PathBuf>) {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, postgres.clone()).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));
    set_project_mode(&mut client, &lead, "off").await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(&root, postgres).await;
    let mut client = instruction_updates(&server, 4).await;
    assert!(!server.has_session_slot(&lead), "the parent stays unloaded");
    let before = instruction_reads(&project);
    let page = client
        .rpc("session.history.static", json!({"sessionId":member}))
        .await;
    assert_ok(&page);
    assert_eq!(page["result"]["cwd"], json!(work));
    assert!(!page["result"]["events"].as_array().unwrap().is_empty());
    assert!(!server.has_session_slot(&member));
    assert!(!server.has_session_slot(&lead));
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": member}))
            .await,
    );
    assert!(
        server.has_session_slot(&member),
        "the member opens after the restart"
    );
    assert!(
        !server.has_session_slot(&lead),
        "opening the member must not load its parent"
    );
    let body = turn_messages(&mut client, &model, &member, "main", "after restart").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert!(body.contains("USER_RULE_2986"), "{body}");
    assert_eq!(instruction_reads(&project), before);
    assert_eq!(
        effective(&mut client, &member).await,
        ("off".into(), "auto".into())
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_member_reads_the_persisted_switch_before_its_parent() {
    restarted_member_keeps_switch(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_a_restarted_member_reads_the_persisted_switch_before_its_parent() {
    restarted_member_keeps_switch(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_opening_while_its_parent_disables_never_reads() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));
    unload_member(&mut client, &server, &lead, &member).await;

    let mut hold = hold_host_restore(&member, "main");
    let attach = client
        .send("session.attach", json!({"sessionId": member}))
        .await;
    settled("the member host restore was held", hold.arrived()).await;
    let at_hold = instruction_reads(&project);
    settled(
        "the parent disabled while the member opened",
        set_project_mode(&mut client, &lead, "off"),
    )
    .await;
    hold.release();
    assert_ok(&client.response(attach).await);
    let body = turn_messages(&mut client, &model, &member, "main", "after opening").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert_eq!(
        instruction_reads(&project),
        at_hold,
        "no read starts after the parent disabled"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_read_racing_its_parent_disable_never_writes() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));

    std::fs::write(&project, "PROJECT_RULE_NEW").unwrap();
    let mut held = hold_read_after_check(&member, "r6-refresh");
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId": member, "branchId": "main"}),
        )
        .await;
    settled("the member refresh reached its read", held.arrived()).await;
    settled(
        "the parent disabled while the member refreshed",
        set_project_mode(&mut client, &lead, "off"),
    )
    .await;
    held.release();
    let _ = client.response(refresh).await;
    assert!(
        !history_text(&mut client, &member)
            .await
            .contains("PROJECT_RULE_NEW"),
        "a read that raced the disable must never land"
    );

    refresh_main(&mut client, &member).await;
    let body = turn_messages(&mut client, &model, &member, "main", "after off").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert!(body.contains("USER_RULE_2986"), "{body}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_parent_switch_refuses_member_attach() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (_project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    set_project_mode(&mut client, &lead, "off").await;
    unload_member(&mut client, &server, &lead, &member).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let database = root.join("native/dimcode.sqlite");
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE timeline_events SET body='not architecture' \
             WHERE session_id=?1 AND kind='host-config/updated'",
            [&lead],
        )
        .unwrap();
    let (server, _, _) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let reply = client
        .rpc("session.attach", json!({"sessionId": member}))
        .await;
    assert!(
        reply.get("error").is_some(),
        "an unreadable parent switch must refuse the member: {reply}"
    );
    assert!(server.agent().unwrap().get_session(&lead).is_none());

    server.shutdown();
    server.join().await.unwrap();
}

async fn host_config_events(server: &RunningServer, session_id: &str) -> usize {
    let session = server.agent().unwrap().get_session(session_id).unwrap();
    chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| match &event.kind {
            EventKind::Extension(extension) => extension.key().starts_with("host-config/"),
            _ => false,
        })
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_settled_session_restarts_without_extra_host_config_events() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (_project, _user) = files(&root);
    let work = root.join("work");
    let off = create_leader(&mut client, &work, Some("off"), None).await;
    let on = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &off, "main", "warm").await;
    turn_messages(&mut client, &model, &on, "main", "warm").await;
    let before = (
        host_config_events(&server, &off).await,
        host_config_events(&server, &on).await,
    );
    let versions = (
        current_version(&mut client, &off).await,
        current_version(&mut client, &on).await,
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    for session in [&off, &on] {
        assert_ok(
            &client
                .rpc("session.attach", json!({"sessionId": session}))
                .await,
        );
    }
    turn_messages(&mut client, &model, &off, "main", "after restart").await;
    turn_messages(&mut client, &model, &on, "main", "after restart").await;
    assert_eq!(
        (
            host_config_events(&server, &off).await,
            host_config_events(&server, &on).await,
        ),
        before,
        "a settled first turn after restart writes no host configuration or prompt change"
    );
    assert_eq!(
        (
            current_version(&mut client, &off).await,
            current_version(&mut client, &on).await,
        ),
        versions
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_parent_disable_keeps_member_modes() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let lead = create_leader(&mut client, &root.join("work"), None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    let before = effective(&mut client, &member).await;
    let version = current_version(&mut client, &lead).await;
    let db = rusqlite::Connection::open(root.join("native/dimcode.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_host BEFORE INSERT ON timeline_events \
         WHEN NEW.kind='host-config/updated' \
         BEGIN SELECT RAISE(ABORT,'write failure'); END;",
    )
    .unwrap();
    let failed = client
        .rpc(
            UPDATE,
            json!({"sessionId":lead,"expectedVersion":version,"projectInstructions":"off"}),
        )
        .await;
    assert!(failed.get("error").is_some(), "{failed}");
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM timeline_events WHERE session_id=?1 AND kind='host-config/updated'",
            [&lead],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    let after = effective(&mut client, &member).await;
    std::fs::write(&project, "MEMBER_RULE_AFTER_REJECTED_PARENT").unwrap();
    refresh_main(&mut client, &member).await;
    let read = turn_messages(
        &mut client,
        &model,
        &member,
        "main",
        "after rejected parent",
    )
    .await;
    assert!(
        read.contains("MEMBER_RULE_AFTER_REJECTED_PARENT"),
        "a rejected parent disable must not cancel the member read token: {read}"
    );
    server.shutdown();
    let _ = server.join().await;
    assert_eq!(after, before, "a rejected parent update changed the member");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_member_attach_waits_for_its_parent_restore() {
    use dim_agent_capabilities::{host_config, prompt::testing::hold_rebuild};
    use rutis::host::CtxHost;

    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let lead = create_leader(&mut client, &root.join("work"), None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    set_project_mode(&mut client, &lead, "off").await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":lead}))
            .await,
    );
    assert!(!server.has_session_slot(&member));
    assert_eq!(effective(&mut client, &lead).await.0, "off");
    let session = server.agent().unwrap().get_session(&lead).unwrap();
    session.idle("main").await.unwrap();
    let part = session
        .diagnostics()
        .unwrap()
        .plugins
        .into_iter()
        .find(|part| part.name == "ToolRegistry")
        .unwrap()
        .id;
    let view = server.root().view(part).unwrap();
    let mut rebuilding = hold_rebuild(&lead, "main");
    let restart = tokio::spawn(view.restart());
    settled("parent prompt is rebuilding", rebuilding.arrived()).await;
    assert!(matches!(
        host_config::get(&session),
        Err(dim_agent_runtime::AgentError::Reloading(_))
    ));
    assert!(matches!(
        host_config::instruction_seed(&session).map(|seed| seed.modes),
        Err(dim_agent_runtime::AgentError::Reloading(_))
    ));
    std::fs::write(&project, "MEMBER_RULE_AFTER_DISABLE").unwrap();
    let before = instruction_reads(&project);
    let mut seeded = hold_member_seed(&member);
    let attach = client
        .send("session.attach", json!({"sessionId":member}))
        .await;
    settled("member read the parent modes", seeded.arrived()).await;
    rebuilding.release();
    settled("parent registry restarted", restart)
        .await
        .unwrap()
        .unwrap();
    settled("parent restored its published configuration", async {
        while host_config::get(&session).is_err() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    seeded.release();
    assert_ok(&client.response(attach).await);
    let modes = effective(&mut client, &member).await;
    let after = turn_messages(&mut client, &model, &member, "main", "after").await;
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(modes.0, "off", "{after}");
    assert_eq!(instruction_reads(&project), before);
    assert!(!after.contains("MEMBER_RULE_AFTER_DISABLE"), "{after}");
}

async fn periodic_read_after_parent_disable(unload: bool) {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) =
        super::instructions::product_with_poll(&root, std::time::Duration::from_millis(250)).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate_default(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));
    refresh_main(&mut client, &member).await;
    let version = client
        .rpc("session.host_config.get", json!({"sessionId":lead}))
        .await["result"]["version"]
        .clone();
    let key = format!(
        "{:?}:{:?}",
        dim_agent_runtime::CollaborationRole::Member,
        work
    );
    let key = key.as_str();
    let mut queued = hold_read_after_check(key, "review-before-open");
    settled(
        "the member periodic worker reached its first token check",
        queued.arrived(),
    )
    .await;
    let mut done = hold_read_after_check(key, "review-worker-done");
    if unload {
        let mut unregistered = hold_member_order(&member);
        wait_until_unloaded(&server, &member).await;
        assert!(!server.has_session_slot(&member));
        settled("the member unregistered", unregistered.arrived()).await;
    }
    assert_ok(
        &client
            .rpc(
                "session.host_config.update",
                json!({"sessionId":lead,"expectedVersion":version,"projectInstructions":"off"}),
            )
            .await,
    );
    let before = instruction_reads(&project);
    std::fs::write(&project, "AFTER_UNLOAD_ONLY").unwrap();
    queued.release();
    settled("the same periodic worker returned", done.arrived()).await;
    done.release();
    let after = instruction_reads(&project);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        after, before,
        "a member read text created after its parent acknowledged the disable (unload={unload}): {after} vs {before}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_loaded_periodic_read_observes_parent_disable() {
    periodic_read_after_parent_disable(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn an_unloaded_periodic_read_observes_parent_disable() {
    periodic_read_after_parent_disable(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_disable_before_the_first_member_registration_in_process() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":lead}))
            .await,
    );
    assert!(!server.has_session_slot(&member));
    assert_eq!(effective(&mut client, &lead).await.0, "auto");

    let mut held = hold_member_seed(&member);
    let attach = client
        .send("session.attach", json!({"sessionId":member}))
        .await;
    settled("the member seeded before register", held.arrived()).await;
    let before = instruction_reads(&project);
    set_project_mode(&mut client, &lead, "off").await;
    held.release();
    assert_ok(&client.response(attach).await);
    let body = turn_messages(&mut client, &model, &member, "main", "after off").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert_eq!(
        body.matches("PROJECT_RULE_2986").count(),
        1,
        "the reopened member must not append a second project rule: {body}"
    );
    assert_eq!(
        instruction_reads(&project),
        before,
        "a member opening during the parent disable reads nothing"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_disable_waits_for_a_member_turn_start_that_captured_auto() {
    use dim_agent_capabilities::prompt::testing::{
        hold_turn_fence, hold_turn_start, hold_turn_written,
    };

    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut updates = instruction_updates(&server, 4).await;
    files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate_default(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));

    let mut start = hold_turn_start(&member);
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":member,"branchId":"main","text":"captured-auto"}),
        )
        .await;
    settled("the member captured its effective modes", start.arrived()).await;
    let mut fence = hold_turn_fence(&member);
    let version = updates.rpc(GET, json!({"sessionId":lead})).await["result"]["version"].clone();
    let disable = updates
        .send(
            UPDATE,
            json!({"sessionId":lead,"expectedVersion":version,"projectInstructions":"off"}),
        )
        .await;
    let mut disable = Box::pin(updates.response(disable));
    tokio::select! {
        _ = fence.arrived() => {}
        reply = &mut disable => panic!("the parent disable returned before the member turn fence: {reply}"),
    }

    let mut written = hold_turn_written(&member);
    start.release();
    assert_ok(&disable.await);
    assert!(
        futures_util::poll!(Box::pin(written.arrived())).is_ready(),
        "the parent disable returned before TurnStart"
    );
    assert_ok(&client.response(submit).await);
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":member,"branchId":"main"}),
            )
            .await,
    );
    let body = turn_messages(&mut client, &model, &member, "main", "after captured auto").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert!(body.contains("USER_RULE_2986"), "{body}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_disable_waits_for_a_prepared_member_turn_start() {
    use dim_agent_capabilities::agent_loop::submit_prepared;
    use dim_agent_capabilities::prompt::testing::{
        hold_turn_fence, hold_turn_start, hold_turn_written,
    };
    use dim_agent_types::InputMessageData;

    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut updates = instruction_updates(&server, 4).await;
    files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate_default(&mut client, &server, &model, &lead, "hello").await;
    assert!(body_for(&model, &member).contains("PROJECT_RULE_2986"));

    let session = server.agent().unwrap().get_session(&member).unwrap();
    let line = session.line("main").unwrap();
    let through = line.sequence();
    let identity = session.config().model.clone();
    let mut start = hold_turn_start(&member);
    let prepared = tokio::spawn(async move {
        submit_prepared(
            &line,
            through,
            InputMessageData {
                submission_id: Some(uuid::Uuid::new_v4().to_string()),
                ..InputMessageData::text("prepared-captured-auto", None)
            },
            dim_agent_types::ModelId {
                provider_id: identity.provider_id,
                model_id: identity.model_id,
            },
            dim_agent_capabilities::host::ResolvedModelConnection {
                connection: ModelConnection::Local,
                failure_policy: None,
                recovery: None,
            },
        )
        .await
        .unwrap()
        .is_some_and(|write| write.written)
    });
    settled(
        "the prepared member captured its effective modes",
        start.arrived(),
    )
    .await;
    let mut fence = hold_turn_fence(&member);
    let version = updates.rpc(GET, json!({"sessionId":lead})).await["result"]["version"].clone();
    let disable = updates
        .send(
            UPDATE,
            json!({"sessionId":lead,"expectedVersion":version,"projectInstructions":"off"}),
        )
        .await;
    let mut disable = Box::pin(updates.response(disable));
    tokio::select! {
        _ = fence.arrived() => {}
        reply = &mut disable => panic!("the parent disable returned before the prepared turn fence: {reply}"),
    }

    let mut written = hold_turn_written(&member);
    start.release();
    assert_ok(&disable.await);
    assert!(
        futures_util::poll!(Box::pin(written.arrived())).is_ready(),
        "the parent disable returned before the prepared TurnStart"
    );
    assert!(prepared.await.unwrap());
    session.idle("main").await.unwrap();
    let body = turn_messages(&mut client, &model, &member, "main", "after prepared auto").await;
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert!(body.contains("USER_RULE_2986"), "{body}");

    server.shutdown();
    server.join().await.unwrap();
}

fn tool_names(request: &dim_agent_types::ModelRequest) -> Vec<String> {
    request
        .tools
        .as_ref()
        .map(|tools| tools.iter().map(|tool| tool.name.clone()).collect())
        .unwrap_or_default()
}

fn register_tool(server: &RunningServer, session: &dim_agent_runtime::Session, name: &'static str) {
    use dim_agent_capabilities::tool_registry::{ToolRegistry, definition};
    let registry = session.session_service::<ToolRegistry>().unwrap();
    let mut tool = definition(name, name, json!({"type":"object"}));
    tool.risk = Some("read".into());
    registry
        .register(
            server.root(),
            tool,
            move |_, _| Box::pin(async move { Ok(ToolResult::text(format!("handled {name}"))) }),
            None,
        )
        .unwrap();
}

pub(super) async fn first_and_second_tool_requests(
    client: &mut Client,
    server: &RunningServer,
    model: &Recorder,
    id: &str,
) {
    use dim_agent_capabilities::prompt::testing::{
        hold_tool_adopt, hold_tool_adopted, hold_tool_watch, tool_applied,
    };

    let session = server.agent().unwrap().get_session(id).unwrap();
    let mut adopt = hold_tool_adopt(id, "main");
    let mut watch = hold_tool_watch(id);
    let mut adopted = hold_tool_adopted(id);
    assert!(!futures_util::poll!(Box::pin(adopt.arrived())).is_ready());
    assert!(!futures_util::poll!(Box::pin(watch.arrived())).is_ready());
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"tool after off"}),
        )
        .await;
    settled(
        "the host adoption holds the tool admission",
        adopt.arrived(),
    )
    .await;
    assert_eq!(
        tool_applied(id),
        Some(false),
        "the instruction-only test entered a full host adoption"
    );
    let snapshot = session
        .line("main")
        .unwrap()
        .get::<dim_agent_capabilities::prompt::state::PromptSnapshot>()
        .unwrap();
    assert!(
        snapshot
            .configuration
            .as_ref()
            .is_some_and(|c| c.tools.is_some()),
        "the request could use live tools without a published tool list"
    );
    register_tool(server, &session, "late_tool");
    settled("the tool watcher is waiting for adoption", watch.arrived()).await;
    let registry = session
        .session_service::<dim_agent_capabilities::tool_registry::ToolRegistry>()
        .unwrap();
    settled("the new tool is visible to the registry", async {
        while !registry
            .visible_declarations()
            .iter()
            .any(|tool| tool.name == "late_tool")
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    adopt.release();
    watch.release();
    settled("the tool watcher finished", adopted.arrived()).await;
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();

    let _ = turn_messages(client, model, id, "main", "second turn after off").await;
    let requests = model.requests.lock().unwrap();
    let request = requests
        .iter()
        .rev()
        .find(|request| {
            request
                .metadata
                .as_ref()
                .and_then(|m| m.session_id.as_deref())
                == Some(id)
        })
        .expect("a model request for the session");
    assert!(
        tool_names(request).iter().any(|name| name == "late_tool"),
        "the new tool is missing from the request after the watcher ran: {:?}",
        tool_names(request)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mid_life_disable_does_not_swallow_the_next_tool() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    files(&root);
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = delegate_default(&mut client, &server, &model, &lead, "hello").await;
    let version = client.rpc(GET, json!({"sessionId":member})).await["result"]["version"].clone();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":member,"expectedVersion":version,"tools":["agent","late_tool"]}),
            )
            .await,
    );
    turn_messages(&mut client, &model, &member, "main", "settle member tools").await;
    set_project_mode(&mut client, &lead, "off").await;
    first_and_second_tool_requests(&mut client, &server, &model, &member).await;
    server.shutdown();
    server.join().await.unwrap();
}

fn write_member_skills(home: &Path) {
    for (name, description) in [
        ("docs-style", "Writes product documentation"),
        ("release-ops", "Ships releases"),
    ] {
        let dir = home.join("work/.agents/skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\nFollow {name}.\n"),
        )
        .unwrap();
        super::skills::enable_project_skill_in_settings(home, name);
    }
}

async fn member_skill_names(client: &mut Client, session: &str) -> Vec<String> {
    let reply = client
        .rpc(
            "session.skills",
            json!({"sessionId":session,"branchId":"main"}),
        )
        .await;
    assert_ok(&reply);
    let mut names: Vec<String> = reply["result"]["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skill| skill["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parent_skill_updates_leave_members_alone_and_members_can_be_updated() {
    let home = private_temp_dir("dm-skills-");
    let root = home.path().canonicalize().unwrap();
    write_member_skills(&root);
    let (server, _, model) = product(&root, None).await;
    let mut client = Client::new_version_offering(
        &server,
        false,
        4,
        &[
            "session.host_config.skills",
            "session.host_config.update.skills",
        ],
    )
    .await;
    let work = root.join("work");
    let lead = create_leader(&mut client, &work, None, None).await;
    let (_, member) = delegate(&mut client, &server, &model, &lead, "both skills").await;
    assert_eq!(
        member_skill_names(&mut client, &member).await,
        ["docs-style", "release-ops"]
    );

    let narrowed = client
        .rpc(
            UPDATE,
            json!({"sessionId":lead,"expectedVersion":0,"skills":["docs-style"]}),
        )
        .await;
    assert_ok(&narrowed);
    assert_eq!(
        member_skill_names(&mut client, &member).await,
        ["docs-style", "release-ops"],
        "a parent update reached the member"
    );
    turn_messages(
        &mut client,
        &model,
        &member,
        "main",
        "member after parent update",
    )
    .await;
    let body = body_for(&model, &member);
    assert!(
        body.contains("docs-style") && body.contains("release-ops"),
        "{body}"
    );

    let member_update = client
        .rpc(
            UPDATE,
            json!({"sessionId":member,"expectedVersion":0,"skills":["release-ops"]}),
        )
        .await;
    assert_ok(&member_update);
    assert_eq!(member_update["result"]["skills"], json!(["release-ops"]));
    turn_messages(
        &mut client,
        &model,
        &member,
        "main",
        "member after its own update",
    )
    .await;
    let body = body_for(&model, &member);
    let list_tail = body.rsplit("dim/skills/list").next().unwrap();
    assert!(
        list_tail.contains("release-ops") && !list_tail.contains("docs-style"),
        "{body}"
    );

    server.shutdown();
    server.join().await.unwrap();
}
