use super::*;
use dim_agent_capabilities::prompt::testing::hold_read_after_check;

const BASE_GET: &str = "session.base_prompt.get";
const BASE_REFRESH: &str = "session.base_prompt.refresh";
const BUILTIN_BASE: &str = "You are DimAgent.";
const BUILTIN_SKILLS: &str = "<skills_instructions>";

fn text_version(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    let mut version = String::from("sha256:");
    for byte in digest {
        version.push_str(&format!("{byte:02x}"));
    }
    version
}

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

async fn create_noninteractive_host(client: &mut Client, root: &Path) -> String {
    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId":provider,"displayName":"Fixture",
                    "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:9/v1","auth":{"type":"anonymous"}},
                    "models":[{"modelId":"alpha","displayName":"alpha","status":"active",
                        "capabilities":dim_agent_types::CatalogCapabilities::with_limits(32000,2048)}],"enabled":true
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":provider,"modelId":"alpha"}),
            )
            .await,
    );
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":root.join("work"),"interactive":false,
                "tools":["glob","ask_user","branch"],"systemPrompt":"BASE_HOST",
                "appendSystemPrompt":"OLD_HOST",
                "permissionPolicy":{"preset":"read-only","allowedTools":["glob","ask_user","branch"]}
            }),
        )
        .await;
    assert_ok(&created);
    created["result"]["sessionId"].as_str().unwrap().to_owned()
}

async fn set_branch_text(
    session: &dim_agent_runtime::Session,
    branch: &str,
    source: &str,
    body: &str,
) {
    set_branch_text_at(
        session,
        branch,
        source,
        dim_agent_types::ROOT_BRANCH_ID,
        body,
    )
    .await;
}

async fn set_branch_text_at(
    session: &dim_agent_runtime::Session,
    branch: &str,
    source: &str,
    scope_branch: &str,
    body: &str,
) {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure, PromptSourceAdoption};
    use dim_agent_runtime::{ConfigureOutcome, PromptSourceTarget};
    use dim_agent_types::{PromptDelivery, PromptEntry, PromptScope};

    let scope = PromptScope::Branch {
        timeline: scope_branch.into(),
    };
    let outcome = session
        .line(branch)
        .unwrap()
        .service::<Prompt>()
        .unwrap()
        .configure(PromptConfigure {
            model: None,
            sources: vec![PromptSourceAdoption {
                target: PromptSourceTarget {
                    source: source.into(),
                    scope: scope.clone(),
                },
                entry: Some(PromptEntry {
                    source: source.into(),
                    version: format!("fixture-{branch}-{source}-{scope_branch}"),
                    body: body.into(),
                    scope,
                    delivery: PromptDelivery::System,
                    order: 0,
                }),
                version: None,
            }],
            reload: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(outcome, ConfigureOutcome::Adopted);
}

async fn clear_branch_text(session: &dim_agent_runtime::Session, branch: &str, source: &str) {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure, PromptSourceAdoption};
    use dim_agent_runtime::{ConfigureOutcome, PromptSourceTarget};
    use dim_agent_types::{PromptScope, ROOT_BRANCH_ID};

    let outcome = session
        .line(branch)
        .unwrap()
        .service::<Prompt>()
        .unwrap()
        .configure(PromptConfigure {
            model: None,
            sources: vec![PromptSourceAdoption {
                target: PromptSourceTarget {
                    source: source.into(),
                    scope: PromptScope::Branch {
                        timeline: ROOT_BRANCH_ID.into(),
                    },
                },
                entry: None,
                version: None,
            }],
            reload: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(outcome, ConfigureOutcome::Adopted);
}

async fn old_adoption(
    session: &dim_agent_runtime::Session,
    branch: &str,
    version: u64,
    tools: &[&str],
) {
    use dim_agent_types::ExtensionEvent;

    let line = session.line(branch).unwrap();
    let event = EventKind::Extension(
        ExtensionEvent::new(
            "host-config",
            "adopted",
            json!({"version":version,"tools":tools,"separated":true}),
        )
        .unwrap(),
    );
    line.timeline().append(event.into()).unwrap();
}

async fn adopted_events(session: &dim_agent_runtime::Session, branch: &str) -> usize {
    chain_events(session, branch, ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| event.kind.key() == "host-config/adopted")
        .count()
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
        assert_eq!(requests.len(), 2, "the held request and its retry");
        for request in &requests[..2] {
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
async fn a_running_child_keeps_its_text_through_retry() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle(&child).await.unwrap();
    set_prompts(
        &mut client,
        json!({"base":"CHILD_V2","skills":"CHILD_RULES_V2"}),
    )
    .await;

    let before = model.requests.lock().unwrap().len();
    model.hold.store(true, Ordering::SeqCst);
    model.retry.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":child,"text":"held child"}),
            )
            .await,
    );
    settled("the child request is held", model.entered.notified()).await;
    let adopted = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&adopted);
    assert_eq!(adopted["result"]["outcome"], "adopted", "{adopted}");
    model.release.notify_one();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
            .await,
    );
    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), before + 2, "the held request and its retry");
        for request in &requests[before..before + 2] {
            let system = serde_json::to_string(&request.system).unwrap();
            assert!(
                !system.contains("CHILD_V2") && !system.contains("CHILD_RULES_V2"),
                "{system}"
            );
            assert!(
                system.contains(BUILTIN_BASE) && system.contains(BUILTIN_SKILLS),
                "{system}"
            );
        }
    }
    let (system, _) = turn_on(&mut client, &model, &id, &child, "after the child turn").await;
    assert!(
        system.contains("CHILD_V2") && system.contains("CHILD_RULES_V2"),
        "{system}"
    );
    assert!(!system.contains(BUILTIN_BASE) && !system.contains(BUILTIN_SKILLS));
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
async fn a_tool_only_host_update_is_adopted_on_the_next_turn() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    let version = host["result"]["version"].clone();
    let updated = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"tools":["read"]}),
        )
        .await;
    assert_ok(&updated);
    turn(&mut client, &model, &id, "after tool update").await;
    let tools = tool_names(&model.requests.lock().unwrap()[0]);
    assert!(tools.iter().any(|name| name == "read"), "{tools:?}");
    assert!(!tools.iter().any(|name| name == "glob"), "{tools:?}");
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
        "a zero-cut child starts from its settings text"
    );
    assert!(!system_of(&session, &child).contains(BUILTIN_BASE));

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
async fn a_zero_cut_child_returns_to_the_built_in_text_after_the_override_is_removed() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    turn(&mut client, &model, &id, "prime").await;
    set_prompts(
        &mut client,
        json!({"base":"CHILD_BASE","skills":"CHILD_SKILLS"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, model) = product(&root, None).await;
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"zero"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle(&child).await.unwrap();
    let child_system = system_of(&session, &child);
    assert!(child_system.contains("CHILD_BASE"), "{child_system}");
    assert!(child_system.contains("CHILD_SKILLS"), "{child_system}");
    assert!(!child_system.contains(BUILTIN_BASE));

    set_prompts(&mut client, json!({})).await;
    let main_system = system_of(&session, "main");
    let drifted = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&drifted);
    assert_ne!(
        drifted["result"]["base"]["adoptedVersion"], drifted["result"]["base"]["version"],
        "{drifted}"
    );
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    assert_eq!(refresh["result"]["outcome"], "adopted", "{refresh}");
    turn(&mut client, &model, &id, "main after refresh").await;
    assert_eq!(system_of(&session, "main"), main_system);
    let (system, _) = turn_on(&mut client, &model, &id, &child, "after removal").await;
    assert!(
        system.contains(BUILTIN_BASE) && system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    assert!(!system.contains("CHILD_BASE") && !system.contains("CHILD_SKILLS"));
    assert_eq!(system_of(&session, "main"), main_system);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let current = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    assert_current(&current["result"]);
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let (system, _) = turn_on(&mut client, &model, &id, &child, "after restart").await;
    assert!(
        system.contains(BUILTIN_BASE) && system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    assert!(!system.contains("CHILD_BASE") && !system.contains("CHILD_SKILLS"));
    let changes = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| event.kind.key() == "host-config/updated")
        .count();
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    assert_eq!(refresh["result"]["outcome"], "unchanged", "{refresh}");
    assert_eq!(
        chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.kind.key() == "host-config/updated")
            .count(),
        changes
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_current_branches_do_not_make_the_session_stale() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    turn(&mut client, &model, &id, "prime").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let at = session.line("main").unwrap().sequence();
    let normal = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"normal"}),
        )
        .await;
    assert_ok(&normal);
    let normal = normal["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(normal).await.unwrap();
    let zero = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"zero"}),
        )
        .await;
    assert_ok(&zero);
    let zero = zero["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(zero).await.unwrap();
    let changes = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| event.kind.key() == "host-config/updated")
        .count();
    let current = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    assert_current(&current["result"]);
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    assert_eq!(refresh["result"]["outcome"], "unchanged", "{refresh}");
    assert_eq!(
        chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.kind.key() == "host-config/updated")
            .count(),
        changes
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn main_without_a_text_is_not_reported_current() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    clear_branch_text(
        &session,
        "main",
        dim_agent_capabilities::prompt::sources::BASE,
    )
    .await;
    clear_branch_text(&session, "main", "dim/skills/instructions").await;
    session.idle("main").await.unwrap();
    set_prompts(
        &mut client,
        json!({"base":"MAIN_MISSING_BASE","skills":"MAIN_MISSING_SKILLS"}),
    )
    .await;
    let drifted = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&drifted);
    assert!(
        drifted["result"]["base"]["adoptedVersion"].is_null(),
        "{drifted}"
    );
    assert!(
        drifted["result"]["skills"]["adoptedVersion"].is_null(),
        "{drifted}"
    );
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    assert_eq!(refresh["result"]["outcome"], "adopted", "{refresh}");
    let (system, _) = turn(&mut client, &model, &id, "main restored").await;
    assert!(
        system.contains("MAIN_MISSING_BASE") && system.contains("MAIN_MISSING_SKILLS"),
        "{system}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_child_text_is_reported_and_repaired() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"zero"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle(&child).await.unwrap();
    set_branch_text(
        &session,
        &child,
        dim_agent_capabilities::prompt::sources::BASE,
        "OLD_BASE",
    )
    .await;
    set_branch_text(&session, &child, "dim/skills/instructions", "OLD_SKILLS").await;
    set_branch_text_at(
        &session,
        &child,
        dim_agent_capabilities::prompt::sources::BASE,
        &child,
        "CHILD_SCOPE_BASE",
    )
    .await;
    set_branch_text_at(
        &session,
        &child,
        "dim/skills/instructions",
        &child,
        "CHILD_SCOPE_SKILLS",
    )
    .await;
    session.idle(&child).await.unwrap();
    let main_system = system_of(&session, "main");
    let drifted = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&drifted);
    assert_ne!(
        drifted["result"]["base"]["version"],
        drifted["result"]["base"]["adoptedVersion"]
    );
    let changes = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| event.kind.key() == "host-config/updated")
        .count();
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    assert_eq!(refresh["result"]["outcome"], "adopted", "{refresh}");
    assert_eq!(
        chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.kind.key() == "host-config/updated")
            .count(),
        changes + 1
    );
    let (system, _) = turn_on(&mut client, &model, &id, &child, "repaired").await;
    assert!(
        system.contains(BUILTIN_BASE) && system.contains(BUILTIN_SKILLS),
        "{system}"
    );
    assert!(!system.contains("OLD_BASE") && !system.contains("OLD_SKILLS"));
    assert_eq!(system_of(&session, "main"), main_system);
    set_branch_text_at(
        &session,
        &child,
        dim_agent_capabilities::prompt::sources::BASE,
        &child,
        "LATE_CHILD_BASE",
    )
    .await;
    session.idle(&child).await.unwrap();
    let current = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    assert_current(&current["result"]);
    let refreshed = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refreshed);
    assert_eq!(refreshed["result"]["outcome"], "unchanged", "{refreshed}");
    let adopted = adopted_events(&session, &child).await;
    turn_on(&mut client, &model, &id, &child, "stable child").await;
    assert_eq!(adopted_events(&session, &child).await, adopted);
    assert_eq!(
        chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.kind.key() == "host-config/updated")
            .count(),
        changes + 1
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_reader_adoption_is_repaired_on_the_next_turn() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_noninteractive_host(&mut client, &root).await;
    turn(&mut client, &model, &id, "prime").await;
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"old"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle(&child).await.unwrap();
    assert!(
        system_of(&session, &child).contains(BUILTIN_BASE),
        "the child stops at A before the refresh"
    );
    set_prompts(&mut client, json!({"base":"ROLE_B","skills":"RULES_B"})).await;
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    let version = host["result"]["version"].as_u64().unwrap();
    old_adoption(&session, "main", version, &["glob", "branch"]).await;
    old_adoption(&session, &child, version, &["glob", "branch"]).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, model) = product(&root, None).await;
    turn_on(&mut client, &model, &id, "main", "old main").await;
    turn_on(&mut client, &model, &id, &child, "old child").await;
    {
        let requests = model.requests.lock().unwrap();
        for request in &requests[..2] {
            let system = serde_json::to_string(&request.system).unwrap();
            assert!(
                system.contains("ROLE_B") && system.contains("RULES_B"),
                "{system}"
            );
            let tools = tool_names(request);
            assert!(tools.iter().any(|name| name == "branch"), "{tools:?}");
            assert!(tools.iter().any(|name| name == "ask_user"), "{tools:?}");
        }
    }
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let current = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    assert_current(&current["result"]);
    let main = adopted_events(&session, "main").await;
    let child_events = adopted_events(&session, &child).await;
    turn_on(&mut client, &model, &id, "main", "stable main").await;
    turn_on(&mut client, &model, &id, &child, "stable child").await;
    assert_eq!(adopted_events(&session, "main").await, main);
    assert_eq!(adopted_events(&session, &child).await, child_events);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_reader_adoption_with_the_same_tools_is_repaired_on_the_next_turn() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "ask_user", "branch"]).await;
    turn(&mut client, &model, &id, "prime").await;
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"old"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle(&child).await.unwrap();
    assert!(system_of(&session, &child).contains(BUILTIN_BASE));
    set_prompts(&mut client, json!({"base":"ROLE_B","skills":"RULES_B"})).await;
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    let version = host["result"]["version"].as_u64().unwrap();
    old_adoption(&session, "main", version, &["glob", "ask_user", "branch"]).await;
    old_adoption(&session, &child, version, &["glob", "ask_user", "branch"]).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, model) = product(&root, None).await;
    turn_on(&mut client, &model, &id, "main", "old main").await;
    turn_on(&mut client, &model, &id, &child, "old child").await;
    {
        let requests = model.requests.lock().unwrap();
        for request in &requests[..2] {
            let system = serde_json::to_string(&request.system).unwrap();
            assert!(
                system.contains("ROLE_B") && system.contains("RULES_B"),
                "{system}"
            );
            assert!(tool_names(request).iter().any(|name| name == "ask_user"));
        }
    }
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let current = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    assert_current(&current["result"]);
    let main = adopted_events(&session, "main").await;
    let child_events = adopted_events(&session, &child).await;
    turn_on(&mut client, &model, &id, "main", "stable main").await;
    turn_on(&mut client, &model, &id, &child, "stable child").await;
    assert_eq!(adopted_events(&session, "main").await, main);
    assert_eq!(adopted_events(&session, &child).await, child_events);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_text_is_restored_on_the_next_turn() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let params = json!({"sessionId":id});
    set_prompts(
        &mut client,
        json!({"base":"RESTORE_BASE_B","skills":"KEEP_RULES_B"}),
    )
    .await;
    assert_ok(&client.rpc(BASE_REFRESH, params.clone()).await);
    let (first, _) = turn(&mut client, &model, &id, "adopt").await;
    assert!(first.contains("RESTORE_BASE_B") && first.contains("KEEP_RULES_B"));
    clear_branch_text(
        &session,
        "main",
        dim_agent_capabilities::prompt::sources::BASE,
    )
    .await;
    session.idle("main").await.unwrap();
    assert!(!system_of(&session, "main").contains("RESTORE_BASE_B"));
    let observed = client.rpc(BASE_GET, params.clone()).await;
    let refreshed = client.rpc(BASE_REFRESH, params).await;
    assert_ok(&observed);
    assert_ok(&refreshed);
    assert_eq!(refreshed["result"]["outcome"], "unchanged", "{refreshed}");
    let (next, _) = turn(&mut client, &model, &id, "after revocation").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        next.contains("RESTORE_BASE_B"),
        "lost adopted base: {observed} {refreshed} {next}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_child_text_is_reported_before_refresh() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    assert!(system_of(&session, child).contains(BUILTIN_SKILLS));
    clear_branch_text(&session, child, "dim/skills/instructions").await;
    session.idle(child).await.unwrap();
    assert!(!system_of(&session, child).contains(BUILTIN_SKILLS));
    let observed = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    let refreshed = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&observed);
    assert_ok(&refreshed);
    assert!(
        observed["result"]["skills"]["adoptedVersion"].is_null(),
        "{observed}"
    );
    assert_eq!(refreshed["result"]["outcome"], "adopted", "{refreshed}");
    let (next, _) = turn_on(&mut client, &model, &id, child, "missing skills").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        next.contains(BUILTIN_SKILLS),
        "child still missing Skills: {observed} {refreshed}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ended_branch_without_text_does_not_keep_the_session_stale() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"ended"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    clear_branch_text(&session, child, "dim/skills/instructions").await;
    session.idle(child).await.unwrap();
    let ended = client
        .rpc(
            "session.branch_end",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    assert_ok(&ended);
    let changes = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| event.kind.key() == "host-config/updated")
        .count();
    let current = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    assert_current(&current["result"]);
    let refresh = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&refresh);
    assert_eq!(refresh["result"]["outcome"], "unchanged", "{refresh}");
    assert_eq!(
        chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.kind.key() == "host-config/updated")
            .count(),
        changes
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn get_waits_for_an_interrupted_refresh() {
    use dim_app_server::storage::timeline_testing::hold_publication;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let line = session.line("main").unwrap();
    let params = json!({"sessionId":id});
    set_prompts(&mut client, json!({"base":"PENDING_A","skills":"RULES_A"})).await;
    let mut writing = hold_publication(&id, "main", "test/barrier");
    let barrier = line
        .timeline()
        .append(
            EventKind::Extension(
                dim_agent_types::ExtensionEvent::new("test", "barrier", json!({})).unwrap(),
            )
            .into(),
        )
        .unwrap();
    settled(
        "earlier batch blocked the timeline writer",
        writing.arrived(),
    )
    .await;
    let first = client.send(BASE_REFRESH, params.clone()).await;
    settled("refresh queued behind the earlier batch", async {
        while line.timeline().committed() <= barrier.sequence {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let allocated = line.timeline().committed();
    settled("RPC restart", server.restart("Rpc")).await.unwrap();
    let interrupted = client.response(first).await;
    assert_eq!(
        interrupted["error"]["data"]["appError"],
        "operation_interrupted"
    );
    let mut client = Client::new_version(&server, false, 3).await;
    let mut held = hold_read_after_check(&id, "base-prompt-pair");
    let query = client.send(BASE_GET, params.clone()).await;
    set_prompts(&mut client, json!({"base":"PENDING_B","skills":"RULES_B"})).await;
    assert!(line.sequence() < barrier.sequence);
    let persisted = rusqlite::Connection::open(root.join("native/dimcode.sqlite")).unwrap()
        .query_row(
            "SELECT count(*) FROM timeline_events WHERE session_id=?1 AND kind='host-config/updated'",
            [&id], |row| row.get::<_, i64>(0),
        ).unwrap();
    assert_eq!(
        persisted, 0,
        "A had not yet reached storage when B was saved"
    );
    writing.release();
    settled("A published", line.reached(allocated))
        .await
        .unwrap();
    settled("get resumed after A published", held.arrived()).await;
    held.release();
    let observed = client.response(query).await;
    assert_ok(&observed);
    let later = client.rpc(BASE_GET, params).await;
    assert_ok(&later);
    let (next, _) = turn(&mut client, &model, &id, "after interrupted refresh").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("PENDING_A") && !next.contains("PENDING_B"));
    let pair_b = text_version("PENDING_B");
    let pair_a = text_version("PENDING_A");
    let rules_b = text_version("RULES_B");
    let rules_a = text_version("RULES_A");
    assert_eq!(
        observed["result"]["base"]["version"].as_str(),
        Some(pair_b.as_str())
    );
    assert_eq!(
        observed["result"]["base"]["adoptedVersion"].as_str(),
        Some(pair_a.as_str())
    );
    assert_eq!(
        observed["result"]["skills"]["version"].as_str(),
        Some(rules_b.as_str())
    );
    assert_eq!(
        observed["result"]["skills"]["adoptedVersion"].as_str(),
        Some(rules_a.as_str())
    );
    assert_eq!(
        later["result"]["base"]["version"].as_str(),
        Some(pair_b.as_str())
    );
    assert_eq!(
        later["result"]["base"]["adoptedVersion"].as_str(),
        Some(pair_a.as_str())
    );
    assert_eq!(
        later["result"]["skills"]["version"].as_str(),
        Some(rules_b.as_str())
    );
    assert_eq!(
        later["result"]["skills"]["adoptedVersion"].as_str(),
        Some(rules_a.as_str())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steer_after_mount_does_not_adopt_twice() {
    use dim_app_server::storage::timeline_testing::hold_publication;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let params = json!({"sessionId":id});
    set_prompts(&mut client, json!({"base":"NEW_FOR_STEER"})).await;
    assert_ok(&client.rpc(BASE_REFRESH, params).await);
    let before = adopted_events(&session, "main").await;
    let mut mounted = hold_read_after_check(&id, "host-mounted:main");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"initial"}),
            )
            .await,
    );
    settled("after mount, before origin scan", mounted.arrived()).await;
    assert_eq!(adopted_events(&session, "main").await, before + 1);
    let mut cancelled = hold_publication(&id, "main", "step/model-output-end");
    let steer = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","mode":"steer","text":"replacement"}),
        )
        .await;
    settled("steer cancelled preparation", cancelled.arrived()).await;
    mounted.release();
    cancelled.release();
    assert_ok(&client.response(steer).await);
    session.idle("main").await.unwrap();
    let events = chain_events(&session, "main", ..).await.unwrap();
    let count = |key: &str| events.iter().filter(|e| e.kind.key() == key).count();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(count("turn/start"), 1);
    assert_eq!(model.requests.lock().unwrap().len(), 1);
    assert_eq!(
        count("host-config/adopted"),
        before + 1,
        "same turn adopted twice"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn get_never_reports_a_pair_that_never_existed() {
    use dim_agent_capabilities::host_config::base_prompt_get;
    use futures_util::poll;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let params = json!({"sessionId":id});
    set_prompts(&mut client, json!({"base":"PAIR_B","skills":"PAIR_B"})).await;
    let mut held = hold_read_after_check(&id, "base-prompt-pair");
    let refresh = client.send(BASE_REFRESH, params.clone()).await;
    settled("refresh read B", held.arrived()).await;
    let query = base_prompt_get(&session);
    tokio::pin!(query);
    assert!(poll!(&mut query).is_pending());
    tokio::task::yield_now().await;
    assert!(poll!(&mut query).is_pending());
    set_prompts(&mut client, json!({"base":"PAIR_C","skills":"PAIR_C"})).await;
    held.release();
    let refresh = client.response(refresh).await;
    assert_ok(&refresh);
    assert_eq!(refresh["result"]["outcome"], "adopted", "{refresh}");
    let observed = settled("get finishes", query).await.unwrap().unwrap();
    assert_eq!(observed.base.version, text_version("PAIR_C"));
    assert_eq!(
        observed.base.adopted_version.as_deref(),
        refresh["result"]["base"]["adoptedVersion"].as_str(),
        "get reported a pair that never existed"
    );
    assert_eq!(
        observed.skills.as_ref().unwrap().version,
        text_version("PAIR_C")
    );
    assert_eq!(
        observed.skills.as_ref().unwrap().adopted_version.as_deref(),
        refresh["result"]["skills"]["adoptedVersion"].as_str()
    );
    let later = client.rpc(BASE_GET, params).await;
    assert_ok(&later);
    let pair_c = text_version("PAIR_C");
    assert_eq!(
        later["result"]["base"]["version"].as_str(),
        Some(pair_c.as_str())
    );
    assert_eq!(
        later["result"]["base"]["adoptedVersion"],
        refresh["result"]["base"]["adoptedVersion"]
    );
    assert_eq!(
        later["result"]["skills"]["version"].as_str(),
        Some(pair_c.as_str())
    );
    assert_eq!(
        later["result"]["skills"]["adoptedVersion"],
        refresh["result"]["skills"]["adoptedVersion"]
    );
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

async fn close_during_scan(refresh: bool) {
    use dim_agent_capabilities::host_config::{base_prompt_get, base_prompt_refresh};
    use dim_agent_capabilities::timeline_tree::testing::hold_end_record;
    use dim_agent_runtime::testing::hold_lifecycle;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let params = json!({"sessionId":id});
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"current"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let before = client.rpc(BASE_GET, params.clone()).await;
    assert_ok(&before);
    assert_current(&before["result"]);
    assert!(system_of(&session, child).contains(BUILTIN_BASE));
    assert!(system_of(&session, child).contains(BUILTIN_SKILLS));
    let updates_before = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| event.kind.key() == "host-config/updated")
        .count();
    let version = client.rpc(GET, params.clone()).await;
    assert_ok(&version);
    let mut closed = hold_end_record(&id, child);
    let mut lookup = hold_lifecycle(&id, child);
    let scanning = tokio::spawn({
        let session = session.clone();
        async move {
            if refresh {
                base_prompt_refresh(&session).await.unwrap().unwrap()
            } else {
                (false, base_prompt_get(&session).await.unwrap().unwrap())
            }
        }
    });
    assert_eq!(
        settled("directory selected child", lookup.arrived()).await,
        child
    );
    let ending = client
        .send(
            "session.branch_end",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    settled("child closed before removal", closed.arrived()).await;
    let line = session
        .line(child)
        .expect("directory still has the closing line");
    assert!(line.ended());
    assert!(
        line.get::<PromptSnapshot>().is_none(),
        "prompt still available"
    );
    lookup.release();
    let (written, observed) = settled("scan completed", scanning).await.unwrap();
    closed.release();
    assert_ok(&client.response(ending).await);
    let after = client.rpc(BASE_GET, params.clone()).await;
    assert_ok(&after);
    assert_current(&after["result"]);
    let next = client.rpc(GET, params).await;
    assert_ok(&next);
    let updates_after = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| event.kind.key() == "host-config/updated")
        .count();
    server.shutdown();
    server.join().await.unwrap();
    assert!(!written, "closing a current child caused a refresh write");
    assert_eq!(version["result"]["version"], next["result"]["version"]);
    assert_eq!(updates_after, updates_before);
    assert_eq!(
        observed.base.adopted_version.as_deref(),
        Some(observed.base.version.as_str()),
        "closing a current child reported missing base"
    );
    let skills = observed.skills.unwrap();
    assert_eq!(
        skills.adopted_version.as_deref(),
        Some(skills.version.as_str())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn get_during_a_closing_child_stays_current() {
    close_during_scan(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_during_a_closing_child_writes_nothing() {
    close_during_scan(true).await;
}

async fn interleaved_child(refresh: bool) {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    set_branch_text(
        &session,
        &child,
        dim_agent_capabilities::prompt::sources::BASE,
        "CHILD_BASE",
    )
    .await;
    let initial = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&initial);
    assert_eq!(
        initial["result"]["base"]["adoptedVersion"],
        text_version("CHILD_BASE")
    );
    let initial_base = initial["result"]["base"]["version"].clone();
    let mut held = hold_read_after_check(&id, "base-prompt-pair");
    let request = client
        .send(
            if refresh { BASE_REFRESH } else { BASE_GET },
            json!({"sessionId":id}),
        )
        .await;
    settled("the first branch scan read settings", held.arrived()).await;
    set_prompts(&mut client, json!({"base":"SETTINGS_B"})).await;
    let ended = client
        .rpc(
            "session.branch_end",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    assert_ok(&ended);
    held.release();
    let result = client.response(request).await;
    assert_ok(&result);
    if refresh {
        assert_eq!(result["result"]["outcome"], "adopted", "{result}");
        let (system, _) = turn(&mut client, &model, &id, "after interleaved refresh").await;
        assert!(system.contains("SETTINGS_B"), "{system}");
    } else {
        assert_eq!(
            result["result"]["base"]["version"],
            text_version("SETTINGS_B"),
            "{result}"
        );
        assert_eq!(
            result["result"]["base"]["adoptedVersion"], initial_base,
            "{result}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn get_during_a_child_end_reports_the_old_pair() {
    interleaved_child(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_during_a_child_end_writes_the_new_pair() {
    interleaved_child(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_main_text_change_during_the_window_is_current() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let mut held = hold_read_after_check(&id, "base-prompt-pair");
    let request = client.send(BASE_GET, json!({"sessionId":id})).await;
    settled("the first branch scan read settings", held.arrived()).await;
    set_prompts(&mut client, json!({"base":"MAIN_B"})).await;
    set_branch_text(
        &session,
        "main",
        dim_agent_capabilities::prompt::sources::BASE,
        "MAIN_B",
    )
    .await;
    held.release();
    let result = client.response(request).await;
    assert_ok(&result);
    assert_current(&result["result"]);
    assert_eq!(result["result"]["base"]["version"], text_version("MAIN_B"));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_body_with_different_entry_versions_is_current() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"same"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    set_prompts(&mut client, json!({"base":"SAME_BODY"})).await;
    set_branch_text(
        &session,
        "main",
        dim_agent_capabilities::prompt::sources::BASE,
        "SAME_BODY",
    )
    .await;
    set_branch_text(
        &session,
        &child,
        dim_agent_capabilities::prompt::sources::BASE,
        "SAME_BODY",
    )
    .await;
    let result = client.rpc(BASE_GET, json!({"sessionId":id})).await;
    assert_ok(&result);
    assert_current(&result["result"]);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retry_after_interrupted_refresh() {
    use dim_app_server::storage::timeline_testing::hold_publication;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    assert!(system_of(&session, child).contains(BUILTIN_BASE));
    let line = session.line("main").unwrap();
    let params = json!({"sessionId":id});
    set_prompts(&mut client, json!({"base":"PENDING_A","skills":"RULES_A"})).await;
    let initial = client.rpc(BASE_GET, params.clone()).await;
    assert_ok(&initial);
    assert_ne!(
        initial["result"]["base"]["adoptedVersion"],
        text_version("PENDING_A")
    );
    let mut writer = hold_publication(&id, "main", "test/barrier");
    let barrier = line
        .timeline()
        .append(
            EventKind::Extension(
                dim_agent_types::ExtensionEvent::new("test", "barrier", json!({})).unwrap(),
            )
            .into(),
        )
        .unwrap();
    settled("earlier batch blocks publication", writer.arrived()).await;
    let first = client.send(BASE_REFRESH, params.clone()).await;
    settled("first allocation", async {
        while line.timeline().committed() <= barrier.sequence {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let allocated = line.timeline().committed();
    settled("RPC restart", server.restart("Rpc")).await.unwrap();
    let interrupted = client.response(first).await;
    assert_eq!(
        interrupted["error"]["data"]["appError"],
        "operation_interrupted"
    );
    let mut client = Client::new_version(&server, false, 3).await;
    let mut held = hold_read_after_check(&id, "base-prompt-pair");
    let retry = client.send(BASE_REFRESH, params.clone()).await;
    set_prompts(&mut client, json!({"base":"PENDING_B","skills":"RULES_B"})).await;
    assert!(line.sequence() < barrier.sequence);
    let persisted = rusqlite::Connection::open(root.join("native/dimcode.sqlite")).unwrap()
        .query_row(
            "SELECT count(*) FROM timeline_events WHERE session_id=?1 AND kind='host-config/updated'",
            [&id], |row| row.get::<_, i64>(0),
        ).unwrap();
    assert_eq!(persisted, 0);
    assert!(
        dim_agent_capabilities::host_config::get(&session)
            .unwrap()
            .settings
            .base_prompt
            .is_none()
    );
    assert!(system_of(&session, child).contains(BUILTIN_BASE));
    writer.release();
    settled("unpublished update consumed", line.reached(allocated))
        .await
        .unwrap();
    settled("retry read B after publication", held.arrived()).await;
    held.release();
    let reply = client.response(retry).await;
    assert_ok(&reply);
    assert_eq!(reply["result"]["outcome"], "adopted", "{reply}");
    let later = client.rpc(BASE_GET, params).await;
    assert_ok(&later);
    let (system, _) = turn_on(&mut client, &model, &id, child, "after retry").await;
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        reply["result"]["base"]["version"],
        text_version("PENDING_B")
    );
    assert_eq!(
        later["result"]["base"]["version"],
        text_version("PENDING_B")
    );
    assert!(system.contains("PENDING_B") && !system.contains("PENDING_A"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn get_across_registry_reload() {
    use dim_agent_capabilities::host_config::{base_prompt_get, get};
    use dim_agent_capabilities::tool_registry::ToolRegistry;
    use dim_agent_runtime::testing::hold_lifecycle;
    use rutis::host::CtxHost;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let params = json!({"sessionId":id});
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let old = session.session_service::<ToolRegistry>().unwrap();
    let part = session
        .diagnostics()
        .unwrap()
        .plugins
        .into_iter()
        .find(|part| part.name == "ToolRegistry")
        .unwrap()
        .id;
    let view = server.root().view(part).unwrap();
    set_prompts(&mut client, json!({"base":"REG_A","skills":"RULES_A"})).await;
    let initial = client.rpc(BASE_GET, params.clone()).await;
    assert_ok(&initial);
    assert_ne!(
        initial["result"]["base"]["adoptedVersion"],
        text_version("REG_A")
    );

    let mut entry = hold_lifecycle(&id, "main");
    let query = tokio::spawn({
        let session = session.clone();
        async move { base_prompt_get(&session).await }
    });
    assert_eq!(settled("get found the root", entry.arrived()).await, "main");
    let mut scan = hold_lifecycle(&id, "main");
    entry.release();
    assert_eq!(
        settled("first scan entered main", scan.arrived()).await,
        "main"
    );
    settled("registry restarted", view.restart()).await.unwrap();
    settled("fresh services are available", async {
        loop {
            if let Ok(fresh) = session.session_service::<ToolRegistry>()
                && !Arc::ptr_eq(&fresh, &old)
                && get(&session).is_ok()
                && session
                    .line("main")
                    .unwrap()
                    .get::<PromptSnapshot>()
                    .is_some()
                && session
                    .line("main")
                    .unwrap()
                    .service::<dim_agent_capabilities::skills::SkillsBranch>()
                    .is_ok()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(get(&session).unwrap().settings.base_prompt.is_none());
    let mut refreshing = hold_read_after_check(&id, "base-prompt-pair");
    let write = client.send(BASE_REFRESH, params.clone()).await;
    settled("fresh registry read A", refreshing.arrived()).await;
    let mut reading = hold_read_after_check(&id, "base-prompt-pair");
    scan.release();
    settled("old query read A using fresh sources", reading.arrived()).await;
    set_prompts(&mut client, json!({"base":"REG_B","skills":"RULES_B"})).await;
    assert!(get(&session).unwrap().settings.base_prompt.is_none());
    refreshing.release();
    let written = client.response(write).await;
    assert_ok(&written);
    assert_eq!(written["result"]["outcome"], "adopted");
    assert_eq!(
        written["result"]["base"]["adoptedVersion"],
        text_version("REG_A")
    );
    reading.release();
    let observed = settled("old get finished", query).await.unwrap();
    assert!(
        matches!(
            observed,
            Err(
                dim_agent_capabilities::host_config::BasePromptError::Runtime(
                    dim_agent_runtime::AgentError::Reloading(_)
                )
            )
        ),
        "old get did not return reloading after a registry generation change"
    );
    let later = client.rpc(BASE_GET, params).await;
    assert_ok(&later);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(later["result"]["base"]["version"], text_version("REG_B"));
    assert_eq!(
        later["result"]["base"]["adoptedVersion"],
        text_version("REG_A")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_skills_stored_target() {
    use dim_agent_capabilities::host_config::{base_prompt_get, get};
    use dim_agent_runtime::testing::hold_lifecycle;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let id = create_host_with_skills(&mut client, &root, &["glob", "branch"], Some(vec![])).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    set_prompts(&mut client, json!({"base":"ONLY_BASE"})).await;
    let written = client.rpc(BASE_REFRESH, json!({"sessionId":id})).await;
    assert_ok(&written);
    assert_eq!(written["result"]["outcome"], "adopted");
    let stored = get(&session).unwrap().settings;
    assert_eq!(stored.base_prompt.as_deref(), Some("ONLY_BASE"));
    assert!(stored.skills_instructions.is_none());

    let mut lookup = hold_lifecycle(&id, child);
    let mut query = tokio::spawn({
        let session = session.clone();
        async move { base_prompt_get(&session).await.unwrap().unwrap() }
    });
    let (scanned, result) = settled("stored base query", async {
        tokio::select! {
            result = &mut query => (false, result.unwrap()),
            hit = lookup.arrived() => {
                lookup.release();
                assert_eq!(hit, child);
                (true, query.await.unwrap())
            }
        }
    })
    .await;
    assert!(result.skills.is_none());
    assert_eq!(result.base.version, text_version("ONLY_BASE"));
    assert_eq!(
        result.base.adopted_version.as_ref(),
        Some(&result.base.version)
    );
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        !scanned,
        "scanned an irrelevant child despite a complete base-only target"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skills_reload_during_get() {
    use dim_agent_capabilities::skills::SkillsBranch;
    use rutis::host::CtxHost;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    let id = create_host(&mut client, &root).await;
    let params = json!({"sessionId":id});
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let part = session
        .diagnostics()
        .unwrap()
        .plugins
        .into_iter()
        .find(|part| part.name == "Skills")
        .unwrap()
        .id;
    let view = server.root().view(part).unwrap();
    set_prompts(&mut client, json!({"base":"FIXED_A","skills":"OLD_RULES"})).await;
    let stored = client.rpc(BASE_REFRESH, params.clone()).await;
    assert_ok(&stored);
    assert_eq!(stored["result"]["outcome"], "adopted");
    set_prompts(&mut client, json!({"base":"FIXED_A","skills":"NEW_RULES"})).await;
    let initial = client.rpc(BASE_GET, params.clone()).await;
    assert_ok(&initial);
    assert_eq!(
        initial["result"]["skills"]["version"],
        text_version("NEW_RULES")
    );
    assert_eq!(
        initial["result"]["skills"]["adoptedVersion"],
        text_version("OLD_RULES")
    );
    let mut reading = hold_read_after_check(&id, "base-prompt-pair");
    let query = client.send(BASE_GET, params.clone()).await;
    settled("get sampled A and new rules", reading.arrived()).await;
    set_prompts(
        &mut client,
        json!({"base":"FIXED_B","skills":"OTHER_RULES"}),
    )
    .await;
    let mut replacing = hold_read_after_check(&id, "skills-provider");
    let restarting = tokio::spawn(view.restart());
    settled("new Skills provider not yet published", replacing.arrived()).await;
    assert!(
        session
            .line("main")
            .unwrap()
            .service::<SkillsBranch>()
            .is_err()
    );
    reading.release();
    let observed = client.response(query).await;
    assert_ok(&observed);
    assert!(
        observed["result"].get("skills").is_some(),
        "get lost Skills while retaining the earlier base: {observed}"
    );
    replacing.release();
    settled("Skills provider returned", restarting)
        .await
        .unwrap()
        .unwrap();
    settled("Skills branch returned", async {
        while session
            .line("main")
            .unwrap()
            .service::<SkillsBranch>()
            .is_err()
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let later = client.rpc(BASE_GET, params).await;
    server.shutdown();
    server.join().await.unwrap();
    assert_ok(&later);
    assert_eq!(later["result"]["base"]["version"], text_version("FIXED_B"));
    assert_eq!(
        later["result"]["skills"]["version"],
        text_version("OTHER_RULES")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_does_not_restore_skills_text_after_the_selection_empties() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with_skills(&mut client, &root, &["glob"], Some(vec!["docs-style"])).await;
    set_prompts(&mut client, json!({"base":"BASE_A","skills":"RULES_A"})).await;
    assert_ok(&client.rpc(BASE_REFRESH, json!({"sessionId":id})).await);
    let (system, _) = turn(&mut client, &model, &id, "adopt RULES_A").await;
    assert!(system.contains("RULES_A"), "{system}");

    set_prompts(&mut client, json!({"base":"BASE_B","skills":"RULES_B"})).await;
    let mut held = hold_read_after_check(&id, "base-prompt-pair");
    let refresh = client.send(BASE_REFRESH, json!({"sessionId":id})).await;
    settled("the refresh read RULES_B", held.arrived()).await;
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    let emptied = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":host["result"]["version"],
                "skills":[]
            }),
        )
        .await;
    assert_ok(&emptied);
    held.release();
    let refreshed = client.response(refresh).await;
    assert_ok(&refreshed);
    assert!(
        refreshed["result"].get("skills").is_none(),
        "the refresh reported Skills text for an empty selection: {refreshed}"
    );
    let (system, _) = turn(&mut client, &model, &id, "empty after the refresh").await;
    assert!(!system.contains("<skills_instructions>"), "{system}");
    assert!(!system.contains("RULES_B"), "{system}");

    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    let widened = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":host["result"]["version"],
                "skills":["docs-style"]
            }),
        )
        .await;
    assert_ok(&widened);
    let (system, _) = turn(&mut client, &model, &id, "restore the original text").await;
    assert!(system.contains("RULES_A"), "{system}");
    assert!(!system.contains("RULES_B"), "{system}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_picks_up_skills_text_when_the_selection_widens_mid_read() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with_skills(&mut client, &root, &["glob"], Some(vec![])).await;
    set_prompts(&mut client, json!({"base":"BASE_A","skills":"RULES_A"})).await;
    assert_ok(&client.rpc(BASE_REFRESH, json!({"sessionId":id})).await);
    let (system, _) = turn(&mut client, &model, &id, "empty selection").await;
    assert!(!system.contains("<skills_instructions>"), "{system}");

    set_prompts(&mut client, json!({"base":"BASE_B","skills":"RULES_B"})).await;
    let mut held = hold_read_after_check(&id, "base-prompt-pair");
    let refresh = client.send(BASE_REFRESH, json!({"sessionId":id})).await;
    settled("the refresh read while empty", held.arrived()).await;
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    let widened = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":host["result"]["version"],
                "skills":["docs-style"]
            }),
        )
        .await;
    assert_ok(&widened);
    held.release();
    let refreshed = client.response(refresh).await;
    assert_ok(&refreshed);
    assert!(
        refreshed["result"].get("skills").is_some(),
        "the refresh left the now-visible Skills text unchanged: {refreshed}"
    );
    let (system, _) = turn(&mut client, &model, &id, "widened after the read").await;
    assert!(system.contains("RULES_B"), "{system}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skills_only_update_keeps_tool_declarations() {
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
    turn(&mut client, &model, id, "before the skills update").await;
    assert_eq!(
        tool_names(&model.requests.lock().unwrap()[0]),
        ["glob", "ask_user"]
    );

    let updated = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["docs-style"]}),
        )
        .await;
    assert_ok(&updated);
    turn(&mut client, &model, id, "after the skills update").await;
    assert_eq!(
        tool_names(&model.requests.lock().unwrap()[1]),
        ["glob", "ask_user"],
        "a skills-only update must not change the model tool declarations"
    );

    let filtered = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":updated["result"]["version"],
                "appendSystemPrompt":"APPEND_TWO"
            }),
        )
        .await;
    assert_ok(&filtered);
    turn(&mut client, &model, id, "after the append update").await;
    assert_eq!(tool_names(&model.requests.lock().unwrap()[2]), ["glob"]);

    let narrowed = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":filtered["result"]["version"],
                "skills":["docs-style","release-ops"]
            }),
        )
        .await;
    assert_ok(&narrowed);
    turn(&mut client, &model, id, "after a filtered skills update").await;
    assert_eq!(
        tool_names(&model.requests.lock().unwrap()[3]),
        ["glob"],
        "a previously filtered Session stays filtered"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn widening_from_empty_reports_a_reloading_skills_provider() {
    use dim_agent_capabilities::skills::SkillsBranch;
    use rutis::host::CtxHost;

    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with_skills(&mut client, &root, &["glob"], Some(vec![])).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let part = session
        .diagnostics()
        .unwrap()
        .plugins
        .into_iter()
        .find(|part| part.name == "Skills")
        .unwrap()
        .id;
    let view = server.root().view(part).unwrap();

    let mut replacing = hold_read_after_check(&id, "skills-provider");
    let restarting = tokio::spawn(view.restart());
    settled(
        "the new Skills provider is not yet published",
        replacing.arrived(),
    )
    .await;
    settled("the branch Skills service is gone", async {
        while session
            .line("main")
            .unwrap()
            .service::<SkillsBranch>()
            .is_ok()
        {
            tokio::task::yield_now().await;
        }
    })
    .await;

    let failed = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["docs-style"]}),
        )
        .await;
    assert_eq!(
        failed["error"]["data"]["appError"], "service_reloading",
        "{failed}"
    );
    let unchanged = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&unchanged);
    assert_eq!(unchanged["result"]["version"], 0, "{unchanged}");

    replacing.release();
    settled("the Skills provider returned", restarting)
        .await
        .unwrap()
        .unwrap();
    settled("the branch Skills service returned", async {
        while session
            .line("main")
            .unwrap()
            .service::<SkillsBranch>()
            .is_err()
        {
            tokio::task::yield_now().await;
        }
    })
    .await;

    let widened = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["docs-style"]}),
        )
        .await;
    assert_ok(&widened);
    let (system, _) = turn(&mut client, &model, &id, "after the retry").await;
    assert!(system.contains("<skills_instructions>"), "{system}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_base_is_restored_when_the_selection_is_empty() {
    let home = private_temp_dir("db-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let id = create_host_with_skills(&mut client, &root, &["glob"], Some(vec![])).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let params = json!({"sessionId":id});
    set_prompts(
        &mut client,
        json!({"base":"RESTORE_BASE_B","skills":"KEEP_RULES_B"}),
    )
    .await;
    assert_ok(&client.rpc(BASE_REFRESH, params.clone()).await);
    let (first, _) = turn(&mut client, &model, &id, "adopt").await;
    assert!(first.contains("RESTORE_BASE_B"), "{first}");
    assert!(!first.contains("<skills_instructions>"), "{first}");
    clear_branch_text(
        &session,
        "main",
        dim_agent_capabilities::prompt::sources::BASE,
    )
    .await;
    session.idle("main").await.unwrap();
    assert!(!system_of(&session, "main").contains("RESTORE_BASE_B"));
    let refreshed = client.rpc(BASE_REFRESH, params).await;
    assert_ok(&refreshed);
    assert_eq!(refreshed["result"]["outcome"], "unchanged", "{refreshed}");
    let (next, _) = turn(&mut client, &model, &id, "after revocation").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        next.contains("RESTORE_BASE_B"),
        "lost adopted base: {refreshed} {next}"
    );
    assert!(!next.contains("<skills_instructions>"), "{next}");
}
