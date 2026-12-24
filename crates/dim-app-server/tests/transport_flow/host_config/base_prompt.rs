use super::*;
use dim_agent_capabilities::prompt::testing::hold_read_after_check;

const BASE_GET: &str = "session.base_prompt.get";
const BASE_REFRESH: &str = "session.base_prompt.refresh";
const BUILTIN_BASE: &str = "You are DimAgent.";
const BUILTIN_SKILLS: &str = "<skills_instructions>";

async fn set_prompts(client: &mut Client, document: Value) {
    let read = client
        .rpc("settings.read", json!({"source":"prompts","scope":"user"}))
        .await;
    assert_ok(&read);
    let updated = client
        .rpc(
            "settings.update",
            json!({
                "source":"prompts","scope":"user",
                "expectedRevision":read["result"]["revision"],
                "document":document
            }),
        )
        .await;
    assert_ok(&updated);
}

fn assert_current(result: &Value) {
    let base = &result["base"];
    assert_eq!(base["version"], base["adoptedVersion"], "{result}");
    if let Some(skills) = result.get("skills") {
        assert_eq!(skills["version"], skills["adoptedVersion"], "{result}");
    }
}

fn tool_names(request: &dim_agent_types::ModelRequest) -> Vec<String> {
    request
        .tools
        .as_ref()
        .map(|tools| tools.iter().map(|tool| tool.name.clone()).collect())
        .unwrap_or_default()
}

async fn turn(client: &mut Client, model: &Recorder, id: &str, text: &str) -> (String, String) {
    turn_on(client, model, id, "main", text).await
}

async fn turn_on(
    client: &mut Client,
    model: &Recorder,
    id: &str,
    branch: &str,
    text: &str,
) -> (String, String) {
    let before = model.requests.lock().unwrap().len();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":branch,"text":text}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":branch}))
            .await,
    );
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), before + 1, "one request for {text}");
    let request = &requests[before];
    assert_eq!(
        request.metadata.as_ref().unwrap().session_id.as_deref(),
        Some(id)
    );
    (
        serde_json::to_string(&request.system).unwrap(),
        serde_json::to_string(&request.messages).unwrap(),
    )
}

async fn fork_session(client: &mut Client, id: &str, at: u64) -> String {
    let reply = client
        .rpc("session.fork", json!({"sessionId":id,"at":at}))
        .await;
    assert_ok(&reply);
    reply["result"]["sessionId"].as_str().unwrap().to_owned()
}

async fn configured_events(session: &dim_agent_runtime::Session) -> usize {
    chain_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| event.kind.key() == "context/configured")
        .count()
}

fn system_of(session: &dim_agent_runtime::Session, branch: &str) -> String {
    session
        .line(branch)
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap()
        .system
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_adopts_from_the_next_turn_and_survives_restart() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();

    let initial = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&initial);
    assert_current(&initial["result"]);
    assert!(initial["result"].get("skills").is_some(), "{initial}");
    turn(&mut client, &model, &id, "prime").await;

    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    let drifted = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&drifted);
    assert_ne!(
        drifted["result"]["base"]["version"], drifted["result"]["base"]["adoptedVersion"],
        "{drifted}"
    );
    assert_ne!(
        drifted["result"]["skills"]["version"], drifted["result"]["skills"]["adoptedVersion"],
        "{drifted}"
    );

    let adopted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&adopted);
    assert_eq!(adopted["result"]["outcome"], "adopted", "{adopted}");
    assert_current(&adopted["result"]);

    set_prompts(&mut client, json!({})).await;
    let reverted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&reverted);
    assert_eq!(reverted["result"]["outcome"], "adopted", "{reverted}");
    assert_current(&reverted["result"]);
    let unchanged = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&unchanged);
    assert_eq!(unchanged["result"]["outcome"], "unchanged", "{unchanged}");

    let (system, messages) = turn(&mut client, &model, &id, "reverted before adoption").await;
    assert!(system.contains(BUILTIN_BASE), "{system}");
    assert!(system.contains(BUILTIN_SKILLS), "{system}");
    assert!(
        !system.contains("BASE_V2") && !system.contains("SKILLS_V2"),
        "{system}"
    );
    assert!(messages.contains("reverted before adoption"), "{messages}");
    let configured = configured_events(&session).await;
    let (system, _) = turn(&mut client, &model, &id, "revert is stable").await;
    assert!(
        system.contains(BUILTIN_BASE) && system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    assert_eq!(
        configured_events(&session).await,
        configured,
        "a reverted and current text does not reconfigure the branch"
    );

    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    let adopted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&adopted);
    assert_eq!(adopted["result"]["outcome"], "adopted", "{adopted}");
    let (system, messages) = turn(&mut client, &model, &id, "after refresh").await;
    assert!(
        system.contains("BASE_V2") && system.contains("SKILLS_V2"),
        "{system}"
    );
    assert!(
        !system.contains(BUILTIN_BASE) && !system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    assert!(messages.contains("after refresh"), "{messages}");
    assert_eq!(configured_events(&session).await, configured + 1);

    let current = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    assert_current(&current["result"]);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let restored = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&restored);
    assert_current(&restored["result"]);
    let (system, messages) = turn(&mut client, &model, &id, "after restart").await;
    assert!(
        system.contains("BASE_V2") && system.contains("SKILLS_V2"),
        "{system}"
    );
    assert!(messages.contains("after restart"), "{messages}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reverted_refresh_keeps_the_model_request_and_records_only_tools() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn(&mut client, &model, &id, "prime").await;
    let first = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ContextConfigured(data) => Some(data.clone()),
            _ => None,
        })
        .next_back()
        .unwrap();

    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    assert_ok(&client.rpc(BASE_REFRESH, json!({"sessionId":id})).await);
    set_prompts(&mut client, json!({})).await;
    assert_ok(&client.rpc(BASE_REFRESH, json!({"sessionId":id})).await);
    turn(&mut client, &model, &id, "reverted").await;

    let request_tools = {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].system, requests[1].system, "same system text");
        assert_eq!(requests[0].tools, requests[1].tools, "same tools");
        assert!(
            requests[1].messages.starts_with(&requests[0].messages),
            "prime history remains"
        );
        requests[0].tools.clone()
    };
    let configured: Vec<_> = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ContextConfigured(data) => Some(data.clone()),
            _ => None,
        })
        .collect();
    let mut expected = first;
    expected.previous = Some(dim_agent_types::PromptReference {
        timeline: expected.timeline.clone(),
        revision: expected.revision.clone(),
    });
    let last = configured.last().unwrap();
    expected.revision = last.revision.clone();
    expected.settings.tools = request_tools.as_ref().map(|tools| tools.as_ref().clone());
    assert_eq!(last, &expected, "only the tool record differs");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skills_empty_session_never_reports_or_adopts_skills() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with_skills(&mut client, &root, &["glob"], Some(Vec::new())).await;

    let initial = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&initial);
    assert_current(&initial["result"]);
    assert!(initial["result"].get("skills").is_none(), "{initial}");

    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    let drifted = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&drifted);
    assert_ne!(
        drifted["result"]["base"]["version"], drifted["result"]["base"]["adoptedVersion"],
        "{drifted}"
    );
    assert!(drifted["result"].get("skills").is_none(), "{drifted}");

    let adopted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&adopted);
    assert_eq!(adopted["result"]["outcome"], "adopted", "{adopted}");
    assert!(adopted["result"].get("skills").is_none(), "{adopted}");
    let (system, _) = turn(&mut client, &model, &id, "without skills").await;
    assert!(system.contains("BASE_V2"), "{system}");
    assert!(
        !system.contains("SKILLS_V2") && !system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_turn_keeps_its_text_through_retry() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;

    let before = model.requests.lock().unwrap().len();
    model.hold.store(true, Ordering::SeqCst);
    model.retry.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"held turn"}),
            )
            .await,
    );
    settled("the running request is held", model.entered.notified()).await;
    let adopted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&adopted);
    assert_eq!(adopted["result"]["outcome"], "adopted", "{adopted}");
    model.release.notify_one();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );

    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), before + 2, "the held request and its retry");
        for request in &requests[before..] {
            let system = serde_json::to_string(&request.system).unwrap();
            assert!(
                !system.contains("BASE_V2") && !system.contains("SKILLS_V2"),
                "{system}"
            );
            assert!(
                system.contains(BUILTIN_BASE) && system.contains(BUILTIN_SKILLS),
                "{system}"
            );
        }
    }
    let (system, _) = turn(&mut client, &model, &id, "after the turn").await;
    assert!(
        system.contains("BASE_V2") && system.contains("SKILLS_V2"),
        "{system}"
    );
    assert!(
        !system.contains(BUILTIN_BASE) && !system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_refreshes_and_host_updates_keep_the_latest_state() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;

    set_prompts(&mut client, json!({"base":"BASE_V1","skills":"SKILLS_V1"})).await;
    let mut held = hold_read_after_check(&id, "base-prompt-pair");
    let first = client.send(BASE_REFRESH, json!({"sessionId":id})).await;
    settled("the first refresh is held after its read", held.arrived()).await;
    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    let second = client.send(BASE_REFRESH, json!({"sessionId":id})).await;

    let current = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    let version = current["result"]["version"].clone();
    let tools = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"tools":["read"]}),
        )
        .await;
    assert_ok(&tools);

    held.release();
    let first = client.response(first).await;
    assert_ok(&first);
    assert_eq!(first["result"]["outcome"], "adopted", "{first}");
    let second = client.response(second).await;
    assert_ok(&second);
    assert_eq!(second["result"]["outcome"], "adopted", "{second}");

    let state = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&state);
    assert_current(&state["result"]);
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    assert_eq!(host["result"]["tools"], json!(["read"]), "{host}");
    let (system, _) = turn(&mut client, &model, &id, "latest text").await;
    assert!(
        system.contains("BASE_V2") && system.contains("SKILLS_V2"),
        "{system}"
    );
    assert!(
        !system.contains("BASE_V1") && !system.contains("SKILLS_V1"),
        "{system}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forks_keep_the_text_of_their_cut() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    turn(&mut client, &model, &id, "prime").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let before_refresh = session.line("main").unwrap().sequence();

    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    let adopted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&adopted);
    let after_refresh = session.line("main").unwrap().sequence();
    turn(&mut client, &model, &id, "after refresh").await;
    let after_adoption = session.line("main").unwrap().sequence();

    for (at, old) in [
        (before_refresh, true),
        (after_refresh, false),
        (after_adoption, false),
    ] {
        let forked = fork_session(&mut client, &id, at).await;
        let (system, _) = turn(&mut client, &model, &forked, "fork turn").await;
        assert_eq!(!system.contains("BASE_V2"), old, "{at}: {system}");
        assert_eq!(!system.contains("SKILLS_V2"), old, "{at}: {system}");
        assert_eq!(system.contains(BUILTIN_BASE), old, "{at}: {system}");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_branch_adopts_from_its_own_next_turn() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    turn(&mut client, &model, &id, "prime main").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let at = session.line("main").unwrap().sequence();
    let mut branches = Vec::new();
    for prompt in ["child one", "child two"] {
        let reply = client
            .rpc(
                "session.branch_create",
                json!({
                    "sessionId":id,"parentBranchId":"main","at":at,"prompt":prompt
                }),
            )
            .await;
        assert_ok(&reply);
        let branch = reply["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned();
        session.idle(&branch).await.unwrap();
        branches.push(branch);
    }

    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    let adopted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&adopted);
    assert!(system_of(&session, "main").contains(BUILTIN_BASE));
    for branch in &branches {
        assert!(
            system_of(&session, branch).contains(BUILTIN_BASE),
            "{branch}"
        );
    }

    turn(&mut client, &model, &id, "main after refresh").await;
    assert!(system_of(&session, "main").contains("BASE_V2"));
    turn_on(
        &mut client,
        &model,
        &id,
        &branches[0],
        "child after refresh",
    )
    .await;
    assert!(system_of(&session, &branches[0]).contains("BASE_V2"));
    assert!(
        system_of(&session, &branches[1]).contains(BUILTIN_BASE),
        "a branch without its own turn keeps the old text"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_keeps_the_agent_prompt_append_and_tools() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    turn(&mut client, &model, &id, "prime").await;
    let profile = client
        .rpc(
            "agent.create",
            json!({"profile":{
                "name":"editor","description":"","systemPrompt":"AGENT_PROFILE"
            }}),
        )
        .await;
    assert_ok(&profile);
    let agent_id = profile["result"]["agentId"].clone();
    assert_ok(
        &client
            .rpc(
                "session.agent.update",
                json!({"sessionId":id,"branchId":"main","agentId":agent_id}),
            )
            .await,
    );
    let before = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&before);

    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    let adopted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&adopted);
    assert_eq!(adopted["result"]["outcome"], "adopted", "{adopted}");
    let after = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&after);
    assert_eq!(
        after["result"]["tools"], before["result"]["tools"],
        "{after}"
    );
    assert_eq!(
        after["result"]["appendSystemPrompt"], before["result"]["appendSystemPrompt"],
        "{after}"
    );

    let (system, _) = turn(&mut client, &model, &id, "after refresh").await;
    assert!(system.contains("AGENT_PROFILE"), "{system}");
    assert!(system.contains("OLD_HOST"), "{system}");
    assert!(
        system.contains("BASE_V2") && system.contains("SKILLS_V2"),
        "{system}"
    );
    assert!(
        !system.contains(BUILTIN_BASE) && !system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    let agent = client
        .rpc(
            "session.agent.get",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert_eq!(agent["result"]["agentId"], agent_id, "{agent}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_session_without_created_refreshes_and_keeps_the_append() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    turn(&mut client, &model, &id, "prime").await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    recovery::old_creation(&root, None, &id, None, None, true).await;

    let (server, mut client, model) = product(&root, None).await;
    let initial = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&initial);
    assert_current(&initial["result"]);
    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    let adopted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&adopted);
    assert_eq!(adopted["result"]["outcome"], "adopted", "{adopted}");
    let (system, _) = turn(&mut client, &model, &id, "after refresh").await;
    assert!(
        system.contains("BASE_V2") && system.contains("SKILLS_V2"),
        "{system}"
    );
    assert!(
        system.contains("OLD_HOST") && system.contains("BASE_HOST"),
        "{system}"
    );
    assert!(
        !system.contains(BUILTIN_BASE) && !system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreadable_settings_fail_without_writing() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    turn(&mut client, &model, &id, "prime").await;
    set_prompts(&mut client, json!({"base":"BASE_V2","skills":"SKILLS_V2"})).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let database = rusqlite::Connection::open(root.join("native/dimcode.sqlite")).unwrap();
    assert_eq!(
        database
            .execute(
                "UPDATE settings_documents SET document='{broken' WHERE source='user/prompts'",
                [],
            )
            .unwrap(),
        1
    );
    drop(database);

    let (server, mut client, model) = product(&root, None).await;
    assert_ok(&client.rpc(GET, json!({"sessionId":id})).await);
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let events = chain_events(&session, "main", ..).await.unwrap().len();
    for method in [BASE_GET, BASE_REFRESH] {
        let reply = client.rpc(method, json!({"sessionId":id})).await;
        assert_eq!(
            reply["error"]["data"]["appError"], "settings_failed",
            "{method}: {reply}"
        );
    }
    let after = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(after.len(), events, "a failed settings read writes nothing");
    let (system, _) = turn(&mut client, &model, &id, "after failed reads").await;
    assert!(
        system.contains(BUILTIN_BASE) && system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    assert!(
        !system.contains("BASE_V2") && !system.contains("SKILLS_V2"),
        "{system}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn base_and_skills_come_from_one_document() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    set_prompts(
        &mut client,
        json!({"base":"PAIR_BASE_B","skills":"PAIR_RULES_B"}),
    )
    .await;
    let mut held = hold_read_after_check(&id, "base-prompt-pair");
    let refresh = client.send(BASE_REFRESH, json!({"sessionId":id})).await;
    settled("the settings pair was read", held.arrived()).await;
    set_prompts(
        &mut client,
        json!({"base":"PAIR_BASE_C","skills":"PAIR_RULES_C"}),
    )
    .await;
    held.release();
    let result = client.response(refresh).await;
    assert_ok(&result);
    assert_current(&result["result"]);
    let (system, _) = turn(&mut client, &model, &id, "one document").await;
    let both = |base: &str, rules: &str| system.contains(base) && system.contains(rules);
    assert!(
        both("PAIR_BASE_B", "PAIR_RULES_B") || both("PAIR_BASE_C", "PAIR_RULES_C"),
        "base and Skills must come from one document: {system}"
    );
    assert!(
        !(system.contains("PAIR_BASE_B") && system.contains("PAIR_RULES_C")),
        "mixed document pair: {system}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_text_only_refresh_keeps_the_model_tools() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let _ = create_host(&mut client, &root).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":root.join("work"), "interactive":false,
                "tools":["glob", "ask_user"],
                "permissionPolicy":{"allowedTools":["glob", "ask_user"]}
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    turn(&mut client, &model, id, "before refresh").await;
    let before = tool_names(&model.requests.lock().unwrap()[0]);
    assert_eq!(before, ["glob", "ask_user"], "creation-time declarations");
    set_prompts(&mut client, json!({"base":"TOOLS_BASE"})).await;
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    assert_eq!(refresh["result"]["outcome"], "adopted", "{refresh}");
    turn(&mut client, &model, id, "after refresh").await;
    let after = tool_names(&model.requests.lock().unwrap()[1]);
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_eq!(
        host["result"]["tools"],
        json!(["glob", "ask_user"]),
        "{host}"
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        after, before,
        "a text-only refresh must keep the model tools"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registry_declarations_match_main_for_creation_tools() {
    use dim_agent_capabilities::tool_registry::ToolRegistry;

    fn names(registry: &ToolRegistry) -> Vec<String> {
        let mut names = registry
            .declarations()
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    fn visible(registry: &ToolRegistry) -> Vec<String> {
        let mut names = registry
            .visible_declarations()
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let _ = create_host(&mut client, &root).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":root.join("work"), "interactive":false,
                "tools":["glob", "ask_user"],
                "permissionPolicy":{"allowedTools":["glob", "ask_user"]}
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = server.agent().unwrap().get_session(id).unwrap();
    let registry = session.session_service::<ToolRegistry>().unwrap();
    assert_eq!(names(&registry), ["ask_user", "glob"]);
    assert_eq!(visible(&registry), ["ask_user", "glob"]);

    turn(&mut client, &model, id, "before refresh").await;
    set_prompts(&mut client, json!({"base":"REGISTRY_BASE"})).await;
    assert_ok(&client.rpc(BASE_REFRESH, json!({"sessionId":id})).await);
    turn(&mut client, &model, id, "after refresh").await;
    let session = server.agent().unwrap().get_session(id).unwrap();
    let registry = session.session_service::<ToolRegistry>().unwrap();
    assert_eq!(names(&registry), ["ask_user", "glob"]);
    assert_eq!(visible(&registry), ["ask_user", "glob"]);
    let after = tool_names(&model.requests.lock().unwrap()[1]);
    assert_eq!(after, ["glob", "ask_user"]);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_append_only_host_update_still_filters_tools() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let _ = create_host(&mut client, &root).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":root.join("work"), "interactive":false,
                "tools":["glob", "ask_user"],
                "permissionPolicy":{"allowedTools":["glob", "ask_user"]},
                "systemPrompt":"BASE_HOST", "appendSystemPrompt":"APPEND_ONE"
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    turn(&mut client, &model, id, "before update").await;
    let before = tool_names(&model.requests.lock().unwrap()[0]);
    assert_eq!(before, ["glob", "ask_user"], "creation-time declarations");
    let updated = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id, "expectedVersion":0,
                "appendSystemPrompt":"APPEND_TWO"
            }),
        )
        .await;
    assert_ok(&updated);
    turn(&mut client, &model, id, "after update").await;
    let after = tool_names(&model.requests.lock().unwrap()[1]);
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_eq!(host["result"]["appendSystemPrompt"], "APPEND_TWO", "{host}");
    assert_eq!(
        host["result"]["tools"],
        json!(["glob", "ask_user"]),
        "{host}"
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        after,
        ["glob"],
        "any written host update filters tools like main"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_noop_update_replies_with_the_verified_append() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let _ = create_host(&mut client, &root).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":root.join("work"), "launchId":uuid::Uuid::new_v4().to_string(),
                "tools":["glob"], "systemPrompt":"BASE_HOST\n\nOLD_HOST"
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    recovery::old_creation(&root, None, &id, Some("BASE_HOST"), Some("OLD_HOST"), false).await;
    let (server, mut client, _) = product(&root, None).await;
    let before = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&before);
    assert_eq!(
        before["result"]["appendSystemPrompt"], "OLD_HOST",
        "{before}"
    );
    let unchanged = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"tools":["glob"]}),
        )
        .await;
    assert_ok(&unchanged);
    let after = client.rpc(GET, json!({"sessionId":id})).await;
    assert_eq!(after["result"], before["result"], "{after}");
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        unchanged["result"], before["result"],
        "a no-op update replies with the verified snapshot"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_zero_cut_child_adopts_both_texts_after_refresh() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    turn(&mut client, &model, &id, "prime").await;
    set_prompts(&mut client, json!({"base":"BASE_TMP"})).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, model) = product(&root, None).await;
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"early"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle(&child).await.unwrap();
    assert!(system_of(&session, "main").contains(BUILTIN_BASE));
    assert!(
        system_of(&session, &child).contains("BASE_TMP"),
        "a zero-cut child starts from the load-time text"
    );

    set_prompts(&mut client, json!({"skills":"RULES_C"})).await;
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    assert_eq!(refresh["result"]["outcome"], "adopted", "{refresh}");
    let (system, _) = turn_on(&mut client, &model, &id, &child, "after refresh").await;
    assert!(system.contains("RULES_C"), "{system}");
    assert!(
        system.contains(BUILTIN_BASE) && !system.contains("BASE_TMP"),
        "the child adopts both texts: {system}"
    );
    let current = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    assert_current(&current["result"]);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cold_session_settings_failure_writes_nothing() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    turn(&mut client, &model, &id, "prime").await;
    set_prompts(&mut client, json!({"base":"COLD_BASE"})).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    {
        let database = rusqlite::Connection::open(root.join("native/dimcode.sqlite")).unwrap();
        assert_eq!(
            database
                .execute(
                    "UPDATE settings_documents SET document='{broken' WHERE source='user/prompts'",
                    [],
                )
                .unwrap(),
            1
        );
    }

    let (server, mut client, _) = product(&root, None).await;
    let database = rusqlite::Connection::open(root.join("native/dimcode.sqlite")).unwrap();
    let count = |kind: &str| {
        database
            .query_row(
                "SELECT count(*) FROM timeline_events WHERE session_id=?1 AND kind=?2",
                [&id[..], kind],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let resumes = count("branch/resume");
    let reply = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_eq!(
        reply["error"]["data"]["appError"], "settings_failed",
        "{reply}"
    );
    assert_eq!(count("host-config/updated"), 0);
    assert_eq!(count("branch/resume"), resumes + 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_a_session_with_queued_refreshes_finishes() {
    use dim_agent_capabilities::host_config::base_prompt_refresh;
    use dim_app_server::storage::timeline_testing::hold_publication;
    use futures_util::poll;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    set_prompts(&mut client, json!({"base":"CLOSE_BASE"})).await;
    let mut writing = hold_publication(&id, "main", "host-config/updated");
    let first = base_prompt_refresh(&session);
    tokio::pin!(first);
    settled("refresh waits for publication", async {
        tokio::select! {
            _ = writing.arrived() => {}
            _ = &mut first => panic!("refresh returned before publication"),
        }
    })
    .await;
    let second = base_prompt_refresh(&session);
    tokio::pin!(second);
    assert!(poll!(&mut second).is_pending());
    let closing = tokio::spawn({
        let session = session.clone();
        async move { session.close().await }
    });
    settled("closing begins", async {
        while !session.is_closing() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    writing.release();
    assert!(settled("first refresh exits", first).await.is_err());
    assert!(settled("queued refresh exits", second).await.is_err());
    settled("close exits", closing).await.unwrap().unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupted_refresh_keeps_its_committed_update() {
    use dim_app_server::storage::timeline_testing::hold_publication;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    set_prompts(&mut client, json!({"base":"ROLE_B"})).await;
    let mut writing = hold_publication(&id, "main", "host-config/updated");
    let params = json!({"sessionId":id});
    let first = client.send(BASE_REFRESH, params.clone()).await;
    settled("refresh allocated the update", writing.arrived()).await;
    settled("RPC restart", server.restart("Rpc")).await.unwrap();
    let result = settled("interrupted reply", client.response(first)).await;
    assert_eq!(
        result["error"]["data"]["appError"], "operation_interrupted",
        "{result}"
    );
    writing.release();
    let mut client = Client::new_version(&server, false, 3).await;
    let retry = settled("retry exits", client.rpc(BASE_REFRESH, params)).await;
    assert_ok(&retry);
    assert_eq!(retry["result"]["outcome"], "unchanged", "{retry}");
    turn(&mut client, &model, &id, "after restart").await;
    let events = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind.key() == "host-config/updated")
            .count(),
        1
    );
    assert!(
        serde_json::to_string(&model.requests.lock().unwrap()[0].system)
            .unwrap()
            .contains("ROLE_B"),
        "a committed refresh may survive an interrupted reply"
    );
    server.shutdown();
    server.join().await.unwrap();
}
