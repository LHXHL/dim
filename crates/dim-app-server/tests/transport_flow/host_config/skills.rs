use super::*;
use dim_agent_runtime::Session;
use dim_agent_types::ToolContent;

const SKILLS_FEATURE: &str = "session.host_config.skills";

fn last_list_state(messages: &str) -> &str {
    let at = messages
        .rfind("dim/skills/list")
        .expect("a skill list state block");
    &messages[at..]
}

pub(super) fn enable_project_skill_in_settings(home: &Path, name: &str) {
    let root = home.join("work/.agents/skills");
    let root = root.canonicalize().unwrap_or(root);
    let id = format!(
        "workspace:{}:{name}",
        root.to_string_lossy().replace('\\', "/")
    );
    let path = home.join("skills.json");
    let mut document = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| json!({"disabledSkillIds": []}));
    let list = document
        .as_object_mut()
        .unwrap()
        .entry("enabledProjectSkillIds")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .unwrap();
    if !list.iter().any(|entry| entry.as_str() == Some(&id)) {
        list.push(json!(id));
    }
    std::fs::write(path, serde_json::to_string(&document).unwrap()).unwrap();
}

fn write_skill(home: &Path, name: &str, description: &str, body: &str) {
    let dir = home.join("work/.agents/skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}\n"),
    )
    .unwrap();
    enable_project_skill_in_settings(home, name);
}

fn write_project_skills(home: &Path) {
    write_skill(
        home,
        "docs-style",
        "Writes product documentation",
        "Follow docs-style.",
    );
    write_skill(home, "release-ops", "Ships releases", "Follow release-ops.");
}

async fn select_model(client: &mut Client) {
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
}

async fn negotiated_client(server: &RunningServer) -> Client {
    let client = Client::new_version_offering(server, false, 3, &[SKILLS_FEATURE]).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!(SKILLS_FEATURE))
    );
    client
}

async fn skill_rows(client: &mut Client, session: &str, branch: &str) -> Vec<Value> {
    let listed = client
        .rpc(
            "session.skills",
            json!({"sessionId":session,"branchId":branch}),
        )
        .await;
    assert_ok(&listed);
    listed["result"]["skills"]
        .as_array()
        .unwrap_or_else(|| panic!("{listed}"))
        .clone()
}

async fn skill_names(client: &mut Client, session: &str, branch: &str) -> Vec<String> {
    let mut names: Vec<String> = skill_rows(client, session, branch)
        .await
        .iter()
        .map(|skill| skill["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

async fn wait_skill_description(
    client: &mut Client,
    session: &str,
    branch: &str,
    name: &str,
    description: &str,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let rows = skill_rows(client, session, branch).await;
        if rows
            .iter()
            .any(|row| row["name"] == name && row["description"] == description)
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the selected Skill never showed {description:?}: {rows:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn latest_skill_list(session: &Session) -> Option<String> {
    chain_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::InputMessage(data) => data.blocks.iter().find_map(|block| {
                let dim_agent_types::InputBlock::Raw { text, .. } = block;
                text.starts_with("<dim-state source=\"dim/skills/list\"")
                    .then(|| text.clone())
            }),
            _ => None,
        })
}

async fn turn_input_blocks(session: &Session, text: &str) -> Vec<String> {
    chain_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::InputMessage(data)
                if data.user.as_ref().is_some_and(|user| {
                    user.content.iter().any(|block| {
                        matches!(
                            block,
                            dim_agent_types::ContentBlock::Text { text: value } if value == text
                        )
                    })
                }) =>
            {
                Some(
                    data.user
                        .as_ref()
                        .unwrap()
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            dim_agent_types::ContentBlock::Text { text } => Some(text.clone()),
                            _ => None,
                        })
                        .collect(),
                )
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no input blocks for {text:?}"))
}

async fn adopted_reference(session: &Session, text: &str, name: &str) -> bool {
    let prefix = format!("<dim-skill name=\"{name}\">");
    turn_input_blocks(session, text)
        .await
        .iter()
        .any(|block| block.starts_with(&prefix))
}

async fn wait_skill_list_adopted(session: &Session, expected: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let adopted = latest_skill_list(session).await;
        if adopted
            .as_deref()
            .is_some_and(|text| text.contains(expected))
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the selected Skill list was not adopted with {expected:?}: {adopted:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn last_tool_result(session: &Session, branch: &str) -> (bool, String) {
    chain_events(session, branch, ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data.results.clone()),
            _ => None,
        })
        .flatten()
        .last()
        .map(|result| match result.result.content {
            ToolContent::Text(text) => (result.result.is_error == Some(true), text),
            other => panic!("unexpected tool content {other:?}"),
        })
        .expect("a tool result")
}

fn model_texts(recorder: &Recorder) -> (String, String) {
    let requests = recorder.requests.lock().unwrap();
    let request = requests.last().expect("a model request");
    (
        serde_json::to_string(&request.system).unwrap(),
        serde_json::to_string(&request.messages).unwrap(),
    )
}

async fn create(client: &mut Client, home: &Path, params: Value) -> String {
    let mut create = json!({"cwd":home.join("work").to_string_lossy()});
    create
        .as_object_mut()
        .unwrap()
        .extend(params.as_object().unwrap().clone());
    let created = client.rpc("session.create", create).await;
    assert_ok(&created);
    created["result"]["sessionId"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_creation_selection_filters_lists_references_and_host_config() {
    let home = private_temp_dir("dh-skills-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = negotiated_client(&server).await;

    let selected = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"],"projectInstructions":"off"}),
    )
    .await;
    assert_eq!(
        skill_names(&mut client, &selected, "main").await,
        ["docs-style"]
    );
    let config = client.rpc(GET, json!({"sessionId":selected})).await;
    assert_eq!(config["result"]["skills"], json!(["docs-style"]));
    let unnegotiated = plain.rpc(GET, json!({"sessionId":selected})).await;
    assert_ok(&unnegotiated);
    assert!(
        unnegotiated["result"].get("skills").is_none(),
        "{unnegotiated}"
    );
    deletion::turn(&mut client, &selected, "describe the session").await;
    let (system, messages) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");
    assert!(
        messages.contains("docs-style") && !messages.contains("release-ops"),
        "{messages}"
    );
    let selected_session = server.agent().unwrap().get_session(&selected).unwrap();
    for (text, name) in [
        ("$skill: release-ops", "release-ops"),
        ("/skill:release-ops", "release-ops"),
    ] {
        deletion::turn(&mut client, &selected, text).await;
        assert!(
            !adopted_reference(&selected_session, text, name).await,
            "{text} adopted {name}"
        );
    }
    for (text, name) in [
        ("$skill: docs-style", "docs-style"),
        ("/skill:docs-style", "docs-style"),
    ] {
        deletion::turn(&mut client, &selected, text).await;
        assert!(
            adopted_reference(&selected_session, text, name).await,
            "{text} did not adopt {name}"
        );
    }
    deletion::turn(
        &mut client,
        &selected,
        "tool:skill {\"skill_name\":\"release-ops\"}",
    )
    .await;
    let (error, text) = last_tool_result(&selected_session, "main").await;
    assert!(
        error && text.contains("Skill release-ops is not offered by this Session"),
        "{error}: {text}"
    );
    deletion::turn(
        &mut client,
        &selected,
        "tool:skill {\"skill_name\":\"docs-style\"}",
    )
    .await;
    let (error, text) = last_tool_result(&selected_session, "main").await;
    assert!(
        !error && text.contains("Skill: docs-style"),
        "{error}: {text}"
    );

    let none = create(
        &mut client,
        home.path(),
        json!({"skills":[],"tools":["skill"]}),
    )
    .await;
    assert!(skill_names(&mut client, &none, "main").await.is_empty());
    let config = client.rpc(GET, json!({"sessionId":none})).await;
    assert_eq!(config["result"]["skills"], json!([]));
    deletion::turn(&mut client, &none, "describe the session").await;
    let (system, messages) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");
    assert!(!messages.contains("dim/skills/list"), "{messages}");
    assert!(
        !messages.contains("docs-style") && !messages.contains("release-ops"),
        "{messages}"
    );
    let none_session = server.agent().unwrap().get_session(&none).unwrap();
    for text in ["/skill:docs-style", "$skill: docs-style"] {
        deletion::turn(&mut client, &none, text).await;
        assert!(
            !adopted_reference(&none_session, text, "docs-style").await,
            "{text} adopted docs-style"
        );
    }
    deletion::turn(
        &mut client,
        &none,
        "tool:skill {\"skill_name\":\"docs-style\"}",
    )
    .await;
    let (error, text) = last_tool_result(&none_session, "main").await;
    assert!(
        error && text.contains("Skill docs-style is not offered by this Session"),
        "{error}: {text}"
    );

    let all = create(&mut client, home.path(), json!({})).await;
    assert_eq!(
        skill_names(&mut client, &all, "main").await,
        ["docs-style", "release-ops"]
    );
    let config = client.rpc(GET, json!({"sessionId":all})).await;
    assert!(config["result"].get("skills").is_none(), "{config}");
    deletion::turn(&mut client, &all, "describe the session").await;
    let (system, messages) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");
    assert!(
        messages.contains("docs-style") && messages.contains("release-ops"),
        "{messages}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_defaults_fill_sessions_without_being_stored_on_agents() {
    for (default, expected) in [
        (Some(Vec::new()), Vec::<&str>::new()),
        (Some(vec!["release-ops".to_string()]), vec!["release-ops"]),
    ] {
        let home = private_temp_dir("dh-skills-default-");
        write_project_skills(home.path());
        let (server, mut client, _) = product_with_defaults(
            home.path(),
            None,
            dim_agent_runtime::SessionConfig {
                skills: default,
                ..Default::default()
            },
        )
        .await;
        select_model(&mut client).await;

        let legacy = create(&mut client, home.path(), json!({})).await;
        assert_eq!(skill_names(&mut client, &legacy, "main").await, expected);

        let created = client
            .rpc(
                "agent.create",
                json!({"profile":{"name":"plain","description":""}}),
            )
            .await;
        assert_ok(&created);
        let plain = created["result"]["agentId"].as_str().unwrap().to_owned();
        let custom = create(&mut client, home.path(), json!({"agentId":plain})).await;
        assert_eq!(skill_names(&mut client, &custom, "main").await, expected);

        let empty = client
            .rpc(
                "agent.create",
                json!({"profile":{"name":"empty","description":"","skills":[]}}),
            )
            .await;
        assert_ok(&empty);
        let empty = empty["result"]["agentId"].as_str().unwrap().to_owned();
        let empty_session = create(&mut client, home.path(), json!({"agentId":empty})).await;
        assert!(
            skill_names(&mut client, &empty_session, "main")
                .await
                .is_empty()
        );

        let chosen = client
            .rpc(
                "agent.create",
                json!({"profile":{"name":"chosen","description":"","skills":["docs-style"]}}),
            )
            .await;
        assert_ok(&chosen);
        let chosen = chosen["result"]["agentId"].as_str().unwrap().to_owned();
        let chosen_session = create(&mut client, home.path(), json!({"agentId":chosen})).await;
        assert_eq!(
            skill_names(&mut client, &chosen_session, "main").await,
            ["docs-style"]
        );

        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_default_is_not_stored_on_the_default_agent() {
    for default in [Some(Vec::new()), Some(vec!["release-ops".to_string()])] {
        let home = private_temp_dir("dh-skills-default-row-");
        let (server, mut client, _) = product_with_defaults(
            home.path(),
            None,
            dim_agent_runtime::SessionConfig {
                skills: default,
                ..Default::default()
            },
        )
        .await;
        let listed = client.rpc("agent.list", json!({})).await;
        assert_ok(&listed);
        let default_id = listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .find(|agent| agent["default"].as_bool() == Some(true))
            .and_then(|agent| agent["agentId"].as_str())
            .unwrap()
            .to_owned();
        let detail = client.rpc("agent.get", json!({"agentId":default_id})).await;
        assert_ok(&detail);
        assert!(
            detail["result"]["profile"].get("skills").is_none(),
            "{detail}"
        );
        let connection =
            rusqlite::Connection::open(home.path().join("native/dimcode.sqlite")).unwrap();
        let stored: String = connection
            .query_row("SELECT profile FROM agents WHERE is_default=1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(!stored.contains("\"skills\""), "{stored}");
        drop(connection);
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_profile_selection_applies_until_the_creation_overrides_it() {
    let home = private_temp_dir("dh-skills-");
    write_project_skills(home.path());
    let (server, mut client, _) = product(home.path(), None).await;
    select_model(&mut client).await;
    let created = client
        .rpc(
            "agent.create",
            json!({"profile":{
                "name":"docs","description":"Writes docs","systemPrompt":"",
                "skills":["release-ops"]
            }}),
        )
        .await;
    assert_ok(&created);
    let agent_id = created["result"]["agentId"].as_str().unwrap().to_owned();

    let inherited = create(&mut client, home.path(), json!({"agentId":agent_id})).await;
    assert_eq!(
        skill_names(&mut client, &inherited, "main").await,
        ["release-ops"]
    );
    let overridden = create(
        &mut client,
        home.path(),
        json!({"agentId":agent_id,"skills":["docs-style"]}),
    )
    .await;
    assert_eq!(
        skill_names(&mut client, &overridden, "main").await,
        ["docs-style"]
    );
    assert_ok(
        &client
            .rpc(
                "session.agent.update",
                json!({"sessionId":overridden,"branchId":"main","agentId":agent_id}),
            )
            .await,
    );
    assert_eq!(
        skill_names(&mut client, &overridden, "main").await,
        ["docs-style"]
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_skill_selections_are_rejected() {
    let home = private_temp_dir("dh-skills-");
    let (server, mut client, _) = product(home.path(), None).await;
    select_model(&mut client).await;
    for (skills, message) in [
        (
            json!(["docs-style", "docs-style"]),
            "Skill docs-style is listed twice",
        ),
        (json!([" "]), "Skill names must not be empty"),
    ] {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd":home.path().join("work").to_string_lossy(),
                    "skills":skills
                }),
            )
            .await;
        assert_eq!(created["error"]["code"], -32602, "{skills}: {created}");
        assert_eq!(created["error"]["message"], message, "{skills}: {created}");
    }
    let profile = client
        .rpc(
            "agent.create",
            json!({"profile":{"name":"bad","description":"","skills":["docs-style","docs-style"]}}),
        )
        .await;
    assert_eq!(profile["error"]["data"]["appError"], "agent_build_failed");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_selection_holds_every_surface_after_refresh_branches_forks_and_restart() {
    let home = private_temp_dir("dh-skills-");
    write_project_skills(home.path());
    let (server, mut client, model) = product(home.path(), None).await;
    select_model(&mut client).await;
    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill","branch"]}),
    )
    .await;

    write_skill(
        home.path(),
        "docs-style",
        "Writes product documentation, refreshed",
        "Follow the refreshed docs-style.",
    );
    assert_ok(
        &client
            .rpc(
                "skills.refresh",
                json!({"cwd":home.path().join("work").to_string_lossy()}),
            )
            .await,
    );
    wait_skill_description(
        &mut client,
        &id,
        "main",
        "docs-style",
        "Writes product documentation, refreshed",
    )
    .await;
    assert_eq!(skill_names(&mut client, &id, "main").await, ["docs-style"]);

    let session = server.agent().unwrap().get_session(&id).unwrap();
    wait_skill_list_adopted(&session, "Writes product documentation, refreshed").await;
    deletion::turn(&mut client, &id, "after the catalog refresh").await;
    let (system, messages) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("docs-style")
            && list.contains("Writes product documentation, refreshed")
            && !list.contains("release-ops"),
        "{list}"
    );
    assert!(
        messages.contains("Writes product documentation, refreshed"),
        "{messages}"
    );
    for text in ["/skill:release-ops", "$skill: release-ops"] {
        deletion::turn(&mut client, &id, text).await;
        assert!(
            !adopted_reference(&session, text, "release-ops").await,
            "{text} adopted release-ops"
        );
    }
    for text in ["/skill:docs-style", "$skill: docs-style"] {
        deletion::turn(&mut client, &id, text).await;
        assert!(
            adopted_reference(&session, text, "docs-style").await,
            "{text} did not adopt docs-style"
        );
    }
    deletion::turn(
        &mut client,
        &id,
        "tool:skill {\"skill_name\":\"release-ops\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        error && text.contains("Skill release-ops is not offered by this Session"),
        "{error}: {text}"
    );
    deletion::turn(
        &mut client,
        &id,
        "tool:skill {\"skill_name\":\"docs-style\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        !error && text.contains("Skill: docs-style"),
        "{error}: {text}"
    );

    let at = client
        .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
        .await["result"]["sequence"]
        .clone();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
            .await,
    );
    assert_eq!(skill_names(&mut client, &id, &child).await, ["docs-style"]);
    let fork = client
        .rpc("session.fork", json!({"sessionId":id,"at":0}))
        .await;
    assert_ok(&fork);
    let fork_id = fork["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(
        skill_names(&mut client, &fork_id, "main").await,
        ["docs-style"]
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(home.path(), None).await;
    let mut restarted_client = negotiated_client(&server).await;
    for key in [&id, &fork_id] {
        assert_eq!(
            skill_names(&mut restarted_client, key, "main").await,
            ["docs-style"]
        );
        let config = restarted_client.rpc(GET, json!({"sessionId":key})).await;
        assert_eq!(config["result"]["skills"], json!(["docs-style"]));
    }
    let session = server.agent().unwrap().get_session(&id).unwrap();
    deletion::turn(&mut restarted_client, &id, "after the restart").await;
    let (system, messages) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("docs-style")
            && list.contains("Writes product documentation, refreshed")
            && !list.contains("release-ops"),
        "{list}"
    );
    assert!(
        messages.contains("Writes product documentation, refreshed"),
        "{messages}"
    );
    for text in ["/skill:release-ops", "$skill: release-ops"] {
        deletion::turn(&mut restarted_client, &id, text).await;
        assert!(
            !adopted_reference(&session, text, "release-ops").await,
            "{text} adopted release-ops"
        );
    }
    for text in ["/skill:docs-style", "$skill: docs-style"] {
        deletion::turn(&mut restarted_client, &id, text).await;
        assert!(
            adopted_reference(&session, text, "docs-style").await,
            "{text} did not adopt docs-style"
        );
    }
    deletion::turn(
        &mut restarted_client,
        &id,
        "tool:skill {\"skill_name\":\"release-ops\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        error && text.contains("Skill release-ops is not offered by this Session"),
        "{error}: {text}"
    );
    deletion::turn(
        &mut restarted_client,
        &id,
        "tool:skill {\"skill_name\":\"docs-style\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        !error && text.contains("Skill: docs-style"),
        "{error}: {text}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

fn write_skills_setting(home: &Path, document: &str) {
    std::fs::write(home.join("skills.json"), document).unwrap();
}

fn forget_imported_skills_setting(home: &Path) {
    let database = rusqlite::Connection::open(home.join("native/dimcode.sqlite")).unwrap();
    database
        .execute(
            "DELETE FROM settings_documents WHERE source='user/skills'",
            [],
        )
        .unwrap();
}

fn all_model_text(recorder: &Recorder) -> String {
    recorder
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| {
            format!(
                "{}\\n{}",
                serde_json::to_string(&request.system).unwrap(),
                serde_json::to_string(&request.messages).unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join("\\n")
}

async fn wait_skills_unavailable(client: &mut Client, session: &str, label: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let reply = client
            .rpc(
                "session.skills",
                json!({"sessionId":session,"branchId":"main"}),
            )
            .await;
        if reply["error"]["data"]["appError"] == "skills_unavailable" {
            assert!(
                reply["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.starts_with("Skill settings read failed")),
                "{reply}"
            );
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{label}: the Session never reported an unavailable catalog: {reply}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn wait_skills_available(client: &mut Client, session: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let reply = client
            .rpc(
                "session.skills",
                json!({"sessionId":session,"branchId":"main"}),
            )
            .await;
        if reply.get("error").is_none() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the Session never recovered its catalog: {reply}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn assert_empty_selection_surfaces(
    client: &mut Client,
    server: &RunningServer,
    model: &Recorder,
    session: &str,
) {
    assert!(
        skill_names(client, session, "main").await.is_empty(),
        "an empty selection must list no Skills"
    );
    deletion::turn(client, session, "describe the session").await;
    let (system, messages) = model_texts(model);
    assert!(!system.contains("<skills_instructions>"), "{system}");
    assert!(!messages.contains("dim/skills/list"), "{messages}");
    assert!(!messages.contains("Skills unavailable"), "{messages}");
    for text in ["$skill: docs-style", "/skill:docs-style"] {
        deletion::turn(client, session, text).await;
        let (_, messages) = model_texts(model);
        assert!(messages.contains(text), "{text}: {messages}");
        assert!(
            !messages.contains("<dim-skill name=\\\"docs-style\\\">"),
            "{text}: {messages}"
        );
        assert!(!messages.contains("Skills unavailable"), "{messages}");
    }
    deletion::turn(
        client,
        session,
        "tool:skill {\"skill_name\":\"docs-style\"}",
    )
    .await;
    let session = server.agent().unwrap().get_session(session).unwrap();
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        error && text.contains("Skill docs-style is not offered by this Session"),
        "{error}: {text}"
    );
    assert!(!text.contains("Skills unavailable"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_selection_ignores_catalog_failures_at_start_and_after_refresh() {
    let home = private_temp_dir("dh-skills-empty-");
    std::fs::create_dir_all(home.path().join("user")).unwrap();
    write_project_skills(home.path());
    write_skills_setting(home.path(), "{broken");
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = negotiated_client(&server).await;
    let broken = client
        .rpc(
            "skills.refresh",
            json!({"cwd":home.path().join("work").to_string_lossy()}),
        )
        .await;
    assert_eq!(
        broken["error"]["data"]["appError"], "skills_unavailable",
        "{broken}"
    );

    let empty = create(
        &mut client,
        home.path(),
        json!({"skills":[],"tools":["skill"]}),
    )
    .await;
    let bare = create(&mut client, home.path(), json!({})).await;
    let selected = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    assert_empty_selection_surfaces(&mut client, &server, &model, &empty).await;
    wait_skills_unavailable(&mut client, &bare, "startup bare").await;
    wait_skills_unavailable(&mut client, &selected, "startup selected").await;

    write_skills_setting(home.path(), r#"{"disabledSkillIds":[]}"#);
    assert_ok(
        &client
            .rpc(
                "skills.refresh",
                json!({"cwd":home.path().join("work").to_string_lossy()}),
            )
            .await,
    );
    wait_skills_available(&mut client, &bare).await;
    wait_skills_available(&mut client, &selected).await;
    assert_empty_selection_surfaces(&mut client, &server, &model, &empty).await;

    let empty_after = create(
        &mut client,
        home.path(),
        json!({"skills":[],"tools":["skill"]}),
    )
    .await;
    forget_imported_skills_setting(home.path());
    write_skills_setting(home.path(), "{broken");
    let broken_again = client
        .rpc(
            "skills.refresh",
            json!({"cwd":home.path().join("work").to_string_lossy()}),
        )
        .await;
    assert_eq!(
        broken_again["error"]["data"]["appError"], "skills_unavailable",
        "{broken_again}"
    );
    wait_skills_unavailable(&mut client, &bare, "refresh bare").await;
    wait_skills_unavailable(&mut client, &selected, "refresh selected").await;
    assert_empty_selection_surfaces(&mut client, &server, &model, &empty_after).await;

    write_skills_setting(home.path(), r#"{"disabledSkillIds":[]}"#);
    assert_ok(
        &client
            .rpc(
                "skills.refresh",
                json!({"cwd":home.path().join("work").to_string_lossy()}),
            )
            .await,
    );
    wait_skills_available(&mut client, &bare).await;
    wait_skills_available(&mut client, &selected).await;
    assert_empty_selection_surfaces(&mut client, &server, &model, &empty_after).await;

    let prompts = all_model_text(&model);
    assert!(!prompts.contains("dim/skills/list"), "{prompts}");
    assert!(!prompts.contains("Skills unavailable"), "{prompts}");
    assert!(!prompts.contains("<skills_instructions>"), "{prompts}");
    server.shutdown();
    server.join().await.unwrap();
}

async fn set_system_prompt_entry(
    session: &Session,
    branch: &str,
    source: &str,
    body: &str,
    order: i32,
) {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure, PromptSourceAdoption};
    use dim_agent_runtime::{ConfigureOutcome, PromptSourceTarget};
    use dim_agent_types::{PromptDelivery, PromptEntry, PromptScope, ROOT_BRANCH_ID};

    let scope = PromptScope::Branch {
        timeline: ROOT_BRANCH_ID.into(),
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
                    version: format!("fixture-{order}"),
                    body: body.into(),
                    scope,
                    delivery: PromptDelivery::System,
                    order,
                }),
                version: None,
            }],
            reload: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(outcome, ConfigureOutcome::Adopted);
}

async fn write_legacy_instructions(session: &Session, branch: &str, body: &str) {
    use dim_agent_types::{
        PromptChange, PromptChangeReason, PromptChangedData, PromptDelivery, PromptEntry,
        PromptScope,
    };
    let event = session
        .line(branch)
        .unwrap()
        .timeline()
        .append(
            EventKind::PromptChanged(PromptChangedData {
                timeline: branch.to_owned(),
                revision: format!("legacy-{branch}"),
                previous: None,
                reason: PromptChangeReason::Refresh,
                changes: vec![PromptChange::Set {
                    entry: PromptEntry {
                        source: "dim/skills/instructions".into(),
                        version: "legacy".into(),
                        body: body.into(),
                        scope: PromptScope::Branch {
                            timeline: branch.to_owned(),
                        },
                        delivery: PromptDelivery::System,
                        order: 30,
                    },
                }],
                inputs: Vec::new(),
            })
            .into(),
        )
        .unwrap();
    settled(
        "the legacy instruction scope is dispatched",
        session.line(branch).unwrap().reached(event.sequence),
    )
    .await
    .expect("the legacy instruction scope is dispatched");
}

async fn create_child(client: &mut Client, session: &str, parent: &str, prompt: &str) -> String {
    let at = client
        .rpc(
            "session.idle",
            json!({"sessionId":session,"branchId":parent}),
        )
        .await["result"]["sequence"]
        .clone();
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":session,"parentBranchId":parent,"at":at,"prompt":prompt}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session,"branchId":child}),
            )
            .await,
    );
    child
}

async fn branch_turn(client: &mut Client, session: &str, branch: &str, text: &str) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":branch,"text":text}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session,"branchId":branch}),
            )
            .await,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restored_empty_selection_drops_pre_upgrade_skills_instructions() {
    const LEGACY_INSTRUCTIONS: &str =
        "<skills_instructions>\nLegacy pre-upgrade skills instructions.\n</skills_instructions>";
    const LEGACY_CHILD_INSTRUCTIONS: &str = "<skills_instructions>\nLegacy pre-upgrade child skills instructions.\n</skills_instructions>";

    let home = private_temp_dir("dh-skills-restore-empty-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = negotiated_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":[],"tools":["skill","branch"]}),
    )
    .await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    set_system_prompt_entry(
        &session,
        "main",
        "dim/skills/instructions",
        LEGACY_INSTRUCTIONS,
        30,
    )
    .await;
    deletion::turn(&mut client, &id, "before upgrade on main").await;
    let (system, _) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");

    let pre_upgrade_cut = client
        .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
        .await["result"]["sequence"]
        .clone();
    let created_child = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId":id,"parentBranchId":"main","at":pre_upgrade_cut,"prompt":"pre-upgrade child"
            }),
        )
        .await;
    assert_ok(&created_child);
    let existing_child = created_child["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":id,"branchId":existing_child}),
            )
            .await,
    );
    set_system_prompt_entry(
        &session,
        &existing_child,
        "dim/skills/instructions",
        LEGACY_CHILD_INSTRUCTIONS,
        31,
    )
    .await;
    branch_turn(&mut client, &id, &existing_child, "before upgrade on child").await;
    let (system, _) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");

    drop(client);
    drop(plain);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(home.path(), None).await;
    let mut client = negotiated_client(&server).await;
    assert!(skill_names(&mut client, &id, "main").await.is_empty());
    let restored = server.agent().unwrap().get_session(&id).unwrap();
    let snapshot = restored
        .line("main")
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    assert!(
        !snapshot
            .entries
            .keys()
            .any(|(source, _)| source == "dim/skills/instructions"),
        "{:?}",
        snapshot.entries.keys().collect::<Vec<_>>()
    );
    deletion::turn(&mut client, &id, "after upgrade on main").await;
    let (system, messages) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");
    assert!(system.contains("DimAgent"), "{system}");
    assert!(!messages.contains("dim/skills/list"), "{messages}");

    branch_turn(&mut client, &id, &existing_child, "after upgrade on child").await;
    let (system, _) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");
    assert!(system.contains("DimAgent"), "{system}");

    let post_upgrade_child = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId":id,"parentBranchId":"main","at":pre_upgrade_cut,"prompt":"child cut before revoke"
            }),
        )
        .await;
    assert_ok(&post_upgrade_child);
    let post_child_id = post_upgrade_child["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":id,"branchId":post_child_id}),
            )
            .await,
    );
    let (system, _) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");
    assert!(system.contains("DimAgent"), "{system}");

    let revokes_after_first_restore = chain_events(&restored, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| match &event.kind {
            EventKind::PromptChanged(data) => data.changes.iter().any(|change| {
                matches!(
                    change,
                    dim_agent_types::PromptChange::Revoke { source, .. }
                        if source == "dim/skills/instructions"
                )
            }),
            _ => false,
        })
        .count();
    assert_eq!(revokes_after_first_restore, 1);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(home.path(), None).await;
    let mut client = negotiated_client(&server).await;
    deletion::turn(&mut client, &id, "after second restore").await;
    let (system, _) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");
    let restored = server.agent().unwrap().get_session(&id).unwrap();
    let revokes_after_second_restore = chain_events(&restored, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| match &event.kind {
            EventKind::PromptChanged(data) => data.changes.iter().any(|change| {
                matches!(
                    change,
                    dim_agent_types::PromptChange::Revoke { source, .. }
                        if source == "dim/skills/instructions"
                )
            }),
            _ => false,
        })
        .count();
    assert_eq!(revokes_after_second_restore, 1);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restore_preserves_stored_system_prompts_for_non_empty_and_agent_sessions() {
    const STORED_BASE: &str = "STORED_BASE_BEFORE_UPGRADE";
    const STORED_SKILLS: &str =
        "<skills_instructions>\nStored skills instructions before upgrade.\n</skills_instructions>";

    let home = private_temp_dir("dh-skills-restore-keep-");
    write_project_skills(home.path());
    let (server, mut plain, _) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = negotiated_client(&server).await;

    let selected = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    let selected_session = server.agent().unwrap().get_session(&selected).unwrap();
    set_system_prompt_entry(&selected_session, "main", "dim/base", STORED_BASE, 0).await;
    set_system_prompt_entry(
        &selected_session,
        "main",
        "dim/skills/instructions",
        STORED_SKILLS,
        30,
    )
    .await;

    let unrestricted = create(&mut client, home.path(), json!({})).await;

    let adopted = create(&mut client, home.path(), json!({"systemPrompt":""})).await;
    let profile = client
        .rpc(
            "agent.create",
            json!({
                "profile":{"name":"custom","description":"","systemPrompt":"ADOPTED_AGENT_PROMPT"}
            }),
        )
        .await;
    assert_ok(&profile);
    assert_ok(
        &client
            .rpc(
                "session.agent.update",
                json!({
                    "sessionId":adopted,"branchId":"main","agentId":profile["result"]["agentId"]
                }),
            )
            .await,
    );

    drop(client);
    drop(plain);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(home.path(), None).await;
    let mut client = negotiated_client(&server).await;

    deletion::turn(&mut client, &selected, "after restore selected").await;
    let (system, _) = model_texts(&model);
    assert!(system.contains(STORED_BASE), "{system}");
    assert!(
        system.contains("Stored skills instructions before upgrade."),
        "{system}"
    );

    deletion::turn(&mut client, &unrestricted, "after restore unrestricted").await;
    let (system, _) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");

    deletion::turn(&mut client, &adopted, "after restore adopted").await;
    let (system, _) = model_texts(&model);
    assert!(system.contains("ADOPTED_AGENT_PROMPT"), "{system}");

    server.shutdown();
    server.join().await.unwrap();
}

const SKILLS_UPDATE_FEATURE: &str = "session.host_config.update.skills";

async fn update_client(server: &RunningServer) -> Client {
    let client =
        Client::new_version_offering(server, false, 3, &[SKILLS_FEATURE, SKILLS_UPDATE_FEATURE])
            .await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!(SKILLS_UPDATE_FEATURE))
    );
    client
}

fn skills_instructions_body(session: &Session) -> Option<String> {
    session
        .line("main")
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap()
        .entries
        .iter()
        .find(|((source, _), _)| source == "dim/skills/instructions")
        .map(|(_, entry)| entry.body.clone())
}

async fn write_prompt_setting(client: &mut Client, document: Value) {
    let read = client
        .rpc("settings.read", json!({"source":"prompts","scope":"user"}))
        .await;
    assert_ok(&read);
    let updated = client
        .rpc(
            "settings.update",
            json!({
                "source":"prompts",
                "scope":"user",
                "expectedRevision":read["result"]["revision"],
                "document":document
            }),
        )
        .await;
    assert_ok(&updated);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_updates_narrow_and_widen_the_selection_for_later_turns() {
    let home = private_temp_dir("dh-skills-update-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(&mut client, home.path(), json!({"tools":["skill"]})).await;
    deletion::turn(&mut client, &id, "conversation-before-the-update").await;

    let narrowed = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["docs-style"]}),
        )
        .await;
    assert_ok(&narrowed);
    assert_eq!(narrowed["result"]["skills"], json!(["docs-style"]));
    assert_eq!(skill_names(&mut client, &id, "main").await, ["docs-style"]);

    deletion::turn(&mut client, &id, "/skill:release-ops").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    assert!(
        !adopted_reference(&session, "/skill:release-ops", "release-ops").await,
        "a removed Skill was expanded after the update"
    );
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("docs-style") && !list.contains("release-ops"),
        "{list}"
    );
    deletion::turn(
        &mut client,
        &id,
        "tool:skill {\"skill_name\":\"release-ops\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        error && text.contains("Skill release-ops is not offered by this Session"),
        "{error}: {text}"
    );
    deletion::turn(
        &mut client,
        &id,
        "tool:skill {\"skill_name\":\"docs-style\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        !error && text.contains("Skill: docs-style"),
        "{error}: {text}"
    );

    let widened = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":narrowed["result"]["version"],
                "skills":["docs-style","release-ops"]
            }),
        )
        .await;
    assert_ok(&widened);
    assert_eq!(
        widened["result"]["skills"],
        json!(["docs-style", "release-ops"])
    );
    deletion::turn(&mut client, &id, "/skill:release-ops").await;
    assert!(
        adopted_reference(&session, "/skill:release-ops", "release-ops").await,
        "a restored Skill was not expanded"
    );
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("docs-style") && list.contains("release-ops"),
        "{list}"
    );
    deletion::turn(
        &mut client,
        &id,
        "tool:skill {\"skill_name\":\"release-ops\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        !error && text.contains("Skill: release-ops"),
        "{error}: {text}"
    );

    let (_, messages) = model_texts(&model);
    assert!(
        messages.contains("conversation-before-the-update"),
        "the conversation before the update was lost: {messages}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn emptying_the_selection_revokes_and_restoring_returns_the_original_instructions() {
    let home = private_temp_dir("dh-skills-emptying-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let original = skills_instructions_body(&session).expect("the creation Skills instructions");
    let (system, _) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");

    let emptied = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":[]}),
        )
        .await;
    assert_ok(&emptied);
    assert_eq!(emptied["result"]["skills"], json!([]));
    deletion::turn(&mut client, &id, "empty-now").await;
    let (system, messages) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(list.contains("cleared=\"true\""), "{list}");
    assert!(
        messages.contains("cleared=\\\"true\\\""),
        "the retired Skill list was not delivered: {messages}"
    );
    assert!(skills_instructions_body(&session).is_none());
    assert!(skill_names(&mut client, &id, "main").await.is_empty());
    deletion::turn(&mut client, &id, "/skill:docs-style").await;
    assert!(!adopted_reference(&session, "/skill:docs-style", "docs-style").await);

    let restored = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":emptied["result"]["version"],
                "skills":["release-ops"]
            }),
        )
        .await;
    assert_ok(&restored);
    deletion::turn(&mut client, &id, "/skill:release-ops").await;
    assert!(adopted_reference(&session, "/skill:release-ops", "release-ops").await);
    assert_eq!(skills_instructions_body(&session), Some(original));
    let (system, _) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("release-ops") && !list.contains("docs-style"),
        "{list}"
    );
    deletion::turn(
        &mut client,
        &id,
        "tool:skill {\"skill_name\":\"docs-style\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        error && text.contains("Skill docs-style is not offered by this Session"),
        "{error}: {text}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_selection_survives_restart_and_keeps_the_sessions_own_instructions() {
    let home = private_temp_dir("dh-skills-restart-selection-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let original = skills_instructions_body(&session).expect("the creation Skills instructions");
    let emptied = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":[]}),
        )
        .await;
    assert_ok(&emptied);
    let version = emptied["result"]["version"].clone();
    deletion::turn(&mut client, &id, "after emptying").await;
    assert_eq!(
        skills_instructions_body(&session),
        None,
        "the emptied Session kept its Skills instructions"
    );
    let (system, _) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");

    write_prompt_setting(&mut client, json!({"skills":"REPLACED_SETTING"})).await;

    drop(client);
    drop(plain);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(home.path(), None).await;
    let mut client = update_client(&server).await;
    let current = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&current);
    assert_eq!(current["result"]["skills"], json!([]));
    assert!(skill_names(&mut client, &id, "main").await.is_empty());

    let restored = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"skills":["release-ops"]}),
        )
        .await;
    assert_ok(&restored);
    deletion::turn(&mut client, &id, "after the restart").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    assert_eq!(skills_instructions_body(&session), Some(original));
    let (system, _) = model_texts(&model);
    assert!(system.contains("<skills_instructions>"), "{system}");
    assert!(!system.contains("REPLACED_SETTING"), "{system}");
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("release-ops") && !list.contains("docs-style"),
        "{list}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_update_without_skills_keeps_the_creation_selection() {
    let home = private_temp_dir("dh-skills-no-key-");
    write_project_skills(home.path());
    let (server, mut plain, _model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    let updated = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"tools":["skill","glob"]}),
        )
        .await;
    assert_ok(&updated);
    assert_eq!(updated["result"]["skills"], json!(["docs-style"]));
    deletion::turn(&mut client, &id, "after a tools-only update").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("docs-style") && !list.contains("release-ops"),
        "{list}"
    );
    deletion::turn(
        &mut client,
        &id,
        "tool:skill {\"skill_name\":\"release-ops\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        error && text.contains("Skill release-ops is not offered by this Session"),
        "{error}: {text}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_host_config_version_changes_no_skill_surface() {
    let home = private_temp_dir("dh-skills-stale-");
    write_project_skills(home.path());
    let (server, mut plain, _) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    let updated = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["release-ops"]}),
        )
        .await;
    assert_ok(&updated);
    let stale = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["docs-style"]}),
        )
        .await;
    assert_eq!(stale["error"]["data"]["appError"], "host_config_conflict");
    assert_eq!(skill_names(&mut client, &id, "main").await, ["release-ops"]);
    let current = client.rpc(GET, json!({"sessionId":id})).await;
    assert_eq!(current["result"]["skills"], json!(["release-ops"]));
    let session = server.agent().unwrap().get_session(&id).unwrap();
    deletion::turn(&mut client, &id, "after the stale write").await;
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("release-ops") && !list.contains("docs-style"),
        "{list}"
    );
    assert_eq!(
        chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.kind.key() == "host-config/updated")
            .count(),
        1
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_turn_keeps_its_pinned_selection() {
    let home = private_temp_dir("dh-skills-running-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"tool:wait {\"millis\":10}"}),
            )
            .await,
    );
    settled(
        "the running turn reached the model",
        model.entered.notified(),
    )
    .await;
    let updated = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["release-ops"]}),
        )
        .await;
    assert_ok(&updated);
    assert_eq!(
        skill_names(&mut client, &id, "main").await,
        ["docs-style"],
        "the running branch reported the newly committed selection"
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":id,
                    "branchId":"main",
                    "text":"tool:skill {\"skill_name\":\"docs-style\"}",
                    "mode":"steer"
                }),
            )
            .await,
    );
    model.release.notify_one();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        !error && text.contains("Skill: docs-style"),
        "the running turn lost its pinned selection: {error}: {text}"
    );
    assert_eq!(skill_names(&mut client, &id, "main").await, ["release-ops"]);

    deletion::turn(
        &mut client,
        &id,
        "tool:skill {\"skill_name\":\"release-ops\"}",
    )
    .await;
    let (error, text) = last_tool_result(&session, "main").await;
    assert!(
        !error && text.contains("Skill: release-ops"),
        "{error}: {text}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_reference_after_an_idle_update_uses_the_new_selection() {
    let home = private_temp_dir("dh-skills-idle-ref-");
    write_project_skills(home.path());
    let (server, mut plain, _) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    let widened = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["docs-style","release-ops"]}),
        )
        .await;
    assert_ok(&widened);
    deletion::turn(&mut client, &id, "/skill:release-ops").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    assert!(
        adopted_reference(&session, "/skill:release-ops", "release-ops").await,
        "the first reference after the idle update used the previous adopted selection"
    );

    let emptied = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":widened["result"]["version"],"skills":[]}),
        )
        .await;
    assert_ok(&emptied);
    deletion::turn(&mut client, &id, "/skill:docs-style").await;
    assert!(
        !adopted_reference(&session, "/skill:docs-style", "docs-style").await,
        "the first reference after the idle update still expanded a removed Skill"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_old_list_does_not_overwrite_the_adopted_selection() {
    let home = private_temp_dir("dh-skills-late-list-");
    write_project_skills(home.path());
    let (server, mut plain, _) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(&mut client, home.path(), json!({"skills":["docs-style"]})).await;
    let mut loading =
        dim_agent_capabilities::prompt::testing::hold_read_after_check(&id, "load-list:main");
    write_skill(
        home.path(),
        "docs-style",
        "Writes product documentation, refreshed",
        "Follow the refreshed docs-style.",
    );
    assert_ok(
        &client
            .rpc(
                "skills.refresh",
                json!({"cwd":home.path().join("work").to_string_lossy()}),
            )
            .await,
    );
    settled("the old list load computed its entry", loading.arrived()).await;

    let widened = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["docs-style","release-ops"]}),
        )
        .await;
    assert_ok(&widened);
    deletion::turn(&mut client, &id, "adopt the widened selection").await;

    let mut consumed = dim_agent_capabilities::prompt::testing::hold_read_after_check(
        &id,
        "list-result-consumed:main",
    );
    loading.release();
    settled("the late list result was consumed", consumed.arrived()).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("docs-style") && list.contains("release-ops"),
        "a late list from before the adoption overwrote the adopted selection: {list}"
    );
    consumed.release();

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_catalog_list_does_not_overtake_the_turn_adoption() {
    use dim_agent_capabilities::prompt::testing::{hold_first_preparation, hold_read_after_check};

    let home = private_temp_dir("dh-skills-list-order-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style","release-ops"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;

    let mut loading = hold_read_after_check(&id, "load-list:main");
    write_skill(
        home.path(),
        "docs-style",
        "Writes product documentation, refreshed",
        "Follow the refreshed docs-style.",
    );
    assert_ok(
        &client
            .rpc(
                "skills.refresh",
                json!({"cwd":home.path().join("work").to_string_lossy()}),
            )
            .await,
    );
    settled("the catalog refresh computed its list", loading.arrived()).await;

    let narrowed = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["docs-style"]}),
        )
        .await;
    assert_ok(&narrowed);

    let mut prepared = hold_first_preparation(&id, "main");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"tool:wait {\"millis\":10}"}),
            )
            .await,
    );
    settled("the first request selected its inputs", prepared.arrived()).await;

    let mut consumed = hold_read_after_check(&id, "list-result-consumed:main");
    loading.release();
    settled("the old catalog list was written", consumed.arrived()).await;
    consumed.release();
    prepared.release();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );

    {
        let requests = model.requests.lock().unwrap();
        let turn = &requests[requests.len() - 2..];
        assert_eq!(turn.len(), 2, "the first request and its tool continuation");
        for request in turn {
            let messages = serde_json::to_string(&request.messages).unwrap();
            let last = last_list_state(&messages);
            assert!(
                last.contains("docs-style") && !last.contains("release-ops"),
                "an unconsumed list from before the adoption became the latest state: {last}"
            );
        }
    }

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_child_branch_and_a_fork_see_the_list_the_parent_was_delivered() {
    use dim_agent_capabilities::prompt::testing::{hold_first_preparation, hold_read_after_check};
    use dim_agent_runtime::testing::branch_events;

    let home = private_temp_dir("dh-skills-adoption-children-");
    write_skill(
        home.path(),
        "docs-style",
        "Writes product documentation",
        "Follow docs-style.",
    );
    enable_project_skill_in_settings(home.path(), "release-ops");
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"tools":["skill","branch"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;

    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":host["result"]["version"],"skills":["docs-style","release-ops"]}),
            )
            .await,
    );

    let mut loading = hold_read_after_check(&id, "load-list:main");
    write_project_skills(home.path());
    assert_ok(
        &client
            .rpc(
                "skills.refresh",
                json!({"cwd":home.path().join("work").to_string_lossy()}),
            )
            .await,
    );
    settled("the catalog refresh computed its list", loading.arrived()).await;

    let mut prepared = hold_first_preparation(&id, "main");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"adopt the widened selection"}),
            )
            .await,
    );
    settled("the first request selected its inputs", prepared.arrived()).await;
    let mut consumed = hold_read_after_check(&id, "list-result-consumed:main");
    loading.release();
    settled("the late catalog list was written", consumed.arrived()).await;
    consumed.release();
    prepared.release();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let at = settled("the adopting turn finishes", session.idle("main"))
        .await
        .unwrap();

    let messages =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    let adopted = last_list_state(&messages);
    assert!(
        adopted.contains("docs-style") && adopted.contains("release-ops"),
        "the parent model did not receive the widened list: {adopted}"
    );
    write_hidden_skill(
        home.path(),
        "release-ops",
        "Ships releases",
        "Follow release-ops.",
    );
    assert_ok(
        &client
            .rpc(
                "skills.refresh",
                json!({"cwd":home.path().join("work").to_string_lossy()}),
            )
            .await,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let hidden = latest_skill_list(&session)
            .await
            .is_some_and(|list| !list.contains("release-ops"));
        if hidden {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the catalog never hid the operator-only Skill"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let child = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child work"}),
        )
        .await;
    assert_ok(&child);
    let child = child["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    settled("the child turn finishes", session.idle(&child))
        .await
        .unwrap();
    let messages =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    let listed = last_list_state(&messages);
    assert!(
        listed.contains("docs-style") && !listed.contains("release-ops"),
        "the child branch listed a Skill its Session does not offer: {listed}"
    );

    let child_at = client
        .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
        .await["result"]["sequence"]
        .clone();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );
    let fork = client
        .rpc(
            "session.fork",
            json!({"sessionId":id,"branchId":child,"at":child_at}),
        )
        .await;
    assert_ok(&fork);
    let fork_id = fork["result"]["sessionId"].as_str().unwrap().to_owned();
    let forked = server.agent().unwrap().get_session(&fork_id).unwrap();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":fork_id,"branchId":"main","text":"fork work"}),
            )
            .await,
    );
    settled("the forked turn finishes", forked.idle("main"))
        .await
        .unwrap();
    let messages =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    assert!(
        messages.contains("fork work"),
        "the forked request lost its own message: {messages}"
    );
    let listed = last_list_state(&messages);
    assert!(
        listed.contains("docs-style") && !listed.contains("release-ops"),
        "the forked session listed a Skill its Session does not offer: {listed}"
    );

    let events = branch_events(&session, "main", ..).await.unwrap();
    let consumed: Vec<&str> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputConsumed(data) => Some(data.input_id.as_str()),
            _ => None,
        })
        .collect();
    let lists: Vec<(u64, &str, bool, &str)> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputMessage(data) => {
                let body = data.blocks.iter().find_map(|block| {
                    let dim_agent_types::InputBlock::Raw { text, .. } = block;
                    text.contains("dim/skills/list").then_some(text.as_str())
                })?;
                Some((
                    event.sequence,
                    event.id.as_str(),
                    data.handover.is_some(),
                    body,
                ))
            }
            _ => None,
        })
        .collect();
    let (handover_at, handover_id, handover_body) = lists
        .iter()
        .rev()
        .find(|(_, _, handover, _)| *handover)
        .map(|(sequence, id, _, body)| (*sequence, *id, *body))
        .expect("the adoption delivered a handover list");
    let (guard, guard_body) = lists
        .iter()
        .find(|(sequence, _, handover, _)| !handover && *sequence > handover_at && *sequence <= at)
        .map(|(_, id, _, body)| (*id, *body))
        .expect("the adoption wrote a plain guard copy within the fork point");
    assert_eq!(
        guard_body, handover_body,
        "the plain guard copy listed a different set than the turn received"
    );
    assert!(
        !consumed.contains(&guard),
        "the plain guard copy was consumed, so the adoption delivered only the handover"
    );
    let changed = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::PromptChanged(data)
                if data.inputs.iter().any(|input| input == handover_id) =>
            {
                Some(data)
            }
            _ => None,
        })
        .expect("the adopting prompt change");
    assert!(
        changed.inputs.len() == 1 && changed.inputs[0] == handover_id,
        "the prompt change registered an input the turn did not consume: {:?}",
        changed.inputs
    );

    let forked_events = dim_agent_runtime::testing::branch_events(&forked, "main", ..)
        .await
        .unwrap();
    assert!(
        forked_events.iter().any(|event| matches!(
            &event.kind,
            EventKind::PromptChanged(data) if data.inputs.iter().any(|input| input == handover_id)
        )),
        "the fork lost the list change the parent turn delivered"
    );
    assert!(
        forked_events.iter().any(|event| matches!(
            &event.kind,
            EventKind::InputConsumed(data) if data.input_id == handover_id
        )),
        "the fork lost the consumption of the delivered list"
    );
    assert!(
        !forked_events.iter().any(|event| event.id == guard),
        "the fork kept the plain guard copy of the list"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plugin_reloading_the_builtin_list_for_a_child_keeps_one_scope() {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure, PromptSourceAdoption};
    use dim_agent_runtime::PromptSourceTarget;
    use dim_agent_types::PromptScope;

    let home = private_temp_dir("dh-skills-child-scope-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style","release-ops"],"tools":["skill","branch"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
    let at = client
        .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
        .await["result"]["sequence"]
        .clone();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    settled("the child turn finishes", session.idle(&child))
        .await
        .unwrap();

    let prompt = session.line(&child).unwrap().service::<Prompt>().unwrap();
    let instructions = PromptSourceTarget {
        source: "dim/skills/instructions".into(),
        scope: PromptScope::Branch {
            timeline: child.clone(),
        },
    };
    write_legacy_instructions(
        &session,
        &child,
        "<skills_instructions>\nLEGACY-TEMP-CHILD\n</skills_instructions>",
    )
    .await;
    settled("the legacy child instructions are adopted", async {
        loop {
            let adopted = session
                .line(&child)
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .entries
                .keys()
                .any(|(source, scope)| {
                    source == "dim/skills/instructions"
                        && matches!(scope, PromptScope::Branch { timeline } if timeline == &child)
                });
            if adopted {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":host["result"]["version"],"appendSystemPrompt":"LEGACY-CHILD-MARK"}),
            )
            .await,
    );
    branch_turn(
        &mut client,
        &id,
        &child,
        "with the legacy temporary instructions",
    )
    .await;
    let (system, _) = model_texts(&model);
    assert!(
        system.contains("LEGACY-TEMP-CHILD") && system.contains("<skills_instructions>"),
        "the fixture lost its inherited or its legacy child instructions: {system}"
    );
    let legacy_revoked = prompt
        .configure(PromptConfigure {
            model: None,
            sources: vec![PromptSourceAdoption {
                target: instructions.clone(),
                entry: None,
                version: Some(1),
            }],
            reload: Vec::new(),
        })
        .await
        .expect("a revoke of the pre-upgrade child-scope instructions");
    assert_eq!(
        legacy_revoked,
        dim_agent_runtime::ConfigureOutcome::Adopted,
        "the revoke did not remove the legacy child-scope instructions"
    );
    branch_turn(&mut client, &id, &child, "after the legacy revoke").await;
    let (system, _) = model_texts(&model);
    assert!(!system.contains("LEGACY-TEMP-CHILD"), "{system}");
    assert!(
        system.contains("<skills_instructions>"),
        "the legacy revoke removed the inherited Skills instructions: {system}"
    );
    let written = prompt
        .configure(PromptConfigure {
            model: None,
            sources: vec![PromptSourceAdoption {
                target: instructions.clone(),
                entry: Some(dim_agent_types::PromptEntry {
                    source: "dim/skills/instructions".into(),
                    version: "child-1".into(),
                    body: "<skills_instructions>\nTEMP-CHILD-INSTR\n</skills_instructions>".into(),
                    scope: instructions.scope.clone(),
                    delivery: dim_agent_types::PromptDelivery::System,
                    order: 30,
                }),
                version: Some(1),
            }],
            reload: Vec::new(),
        })
        .await
        .expect("a child-scoped instructions write");
    assert_eq!(written, dim_agent_runtime::ConfigureOutcome::Adopted);
    branch_turn(&mut client, &id, &child, "with the temporary instructions").await;
    let (system, _) = model_texts(&model);
    assert!(system.contains("TEMP-CHILD-INSTR"), "{system}");
    let revoked = prompt
        .configure(PromptConfigure {
            model: None,
            sources: vec![PromptSourceAdoption {
                target: instructions.clone(),
                entry: None,
                version: Some(2),
            }],
            reload: Vec::new(),
        })
        .await
        .expect("a child-scoped instructions revoke");
    assert_eq!(
        revoked,
        dim_agent_runtime::ConfigureOutcome::Adopted,
        "the revoke did not withdraw the instructions the same target wrote"
    );
    assert_eq!(
        prompt.adopted_version(instructions.clone()),
        Some(2),
        "the revoke left the earlier version in place"
    );
    let late = prompt
        .configure(PromptConfigure {
            model: None,
            sources: vec![PromptSourceAdoption {
                target: instructions.clone(),
                entry: Some(dim_agent_types::PromptEntry {
                    source: "dim/skills/instructions".into(),
                    version: "child-1".into(),
                    body: "<skills_instructions>\nSTALE-V1\n</skills_instructions>".into(),
                    scope: instructions.scope.clone(),
                    delivery: dim_agent_types::PromptDelivery::System,
                    order: 30,
                }),
                version: Some(1),
            }],
            reload: Vec::new(),
        })
        .await
        .expect("a late child-scoped instructions write");
    assert_eq!(late, dim_agent_runtime::ConfigureOutcome::Superseded);
    branch_turn(&mut client, &id, &child, "after the revoke").await;
    let (system, _) = model_texts(&model);
    assert!(
        !system.contains("TEMP-CHILD-INSTR") && !system.contains("STALE-V1"),
        "the revoke left instructions in the system prompt: {system}"
    );
    assert!(
        system.contains("<skills_instructions>"),
        "the revoke removed the inherited Skills instructions: {system}"
    );

    let target = PromptSourceTarget {
        source: "dim/skills/list".into(),
        scope: PromptScope::Branch {
            timeline: child.clone(),
        },
    };
    let outcome = prompt
        .configure(PromptConfigure {
            model: None,
            sources: Vec::new(),
            reload: vec![target],
        })
        .await
        .expect("a child-scoped reload of the builtin list");
    assert_eq!(
        outcome,
        dim_agent_runtime::ConfigureOutcome::Unchanged,
        "reloading the builtin list from the child wrote a second copy of it"
    );

    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":host["result"]["version"],"skills":[]}),
            )
            .await,
    );
    branch_turn(&mut client, &id, &child, "after the empty selection").await;
    let messages = model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .find(|messages| messages.contains("after the empty selection"))
        .expect("the child request after the empty selection");
    let last = last_list_state(&messages);
    assert!(
        last.contains("cleared") && !last.contains("release-ops") && !last.contains("docs-style"),
        "a list the plugin wrote for the child survived the empty selection: {last}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_legacy_child_instruction_scope_is_cleared_after_the_selection_empties() {
    use dim_agent_runtime::testing::branch_events;

    const LEGACY_CHILD: &str =
        "<skills_instructions>\nLegacy child skills instructions.\n</skills_instructions>";

    let home = private_temp_dir("dh-skills-legacy-one-");
    write_project_skills(home.path());
    let (server, mut plain, _) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = negotiated_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":[],"tools":["skill","branch"]}),
    )
    .await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let child = create_child(&mut client, &id, "main", "child").await;
    write_legacy_instructions(&session, &child, LEGACY_CHILD).await;
    let events = branch_events(&session, &child, ..).await.unwrap();
    assert!(
        events.iter().any(|event| matches!(
            &event.kind,
            EventKind::PromptChanged(data)
                if data.changes.iter().any(|change| matches!(
                    change,
                    dim_agent_types::PromptChange::Set { entry }
                        if entry.source == "dim/skills/instructions"
                ))
        )),
        "the fixture lost its legacy child-scope instructions"
    );

    drop(client);
    drop(plain);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(home.path(), None).await;
    let mut client = negotiated_client(&server).await;
    branch_turn(&mut client, &id, &child, "after the upgrade").await;
    let restored = server.agent().unwrap().get_session(&id).unwrap();
    let snapshot = restored
        .line(&child)
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    assert!(
        !snapshot
            .entries
            .keys()
            .any(|(source, _)| source == "dim/skills/instructions"),
        "{:?}",
        snapshot.entries.keys().collect::<Vec<_>>()
    );
    let (system, _) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_child_instruction_scopes_leave_the_system_prompt_when_the_selection_empties() {
    const LEGACY_CHILD: &str =
        "<skills_instructions>\nLegacy child skills instructions.\n</skills_instructions>";
    const LEGACY_GRANDCHILD: &str =
        "<skills_instructions>\nLegacy grandchild skills instructions.\n</skills_instructions>";

    let home = private_temp_dir("dh-skills-legacy-scopes-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = negotiated_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill","branch"]}),
    )
    .await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let child = create_child(&mut client, &id, "main", "child").await;
    write_legacy_instructions(&session, &child, LEGACY_CHILD).await;
    let grandchild = create_child(&mut client, &id, &child, "grandchild").await;
    write_legacy_instructions(&session, &grandchild, LEGACY_GRANDCHILD).await;
    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":host["result"]["version"],"appendSystemPrompt":"legacy"}),
            )
            .await,
    );
    branch_turn(&mut client, &id, &grandchild, "before the upgrade").await;
    let (system, _) = model_texts(&model);
    assert!(
        system.contains("Legacy child skills instructions.")
            && system.contains("Legacy grandchild skills instructions."),
        "the fixture lost one of its legacy instruction scopes: {system}"
    );

    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":host["result"]["version"],"skills":[]}),
            )
            .await,
    );
    branch_turn(&mut client, &id, &grandchild, "after the empty selection").await;
    let (system, _) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");

    drop(client);
    drop(plain);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(home.path(), None).await;
    let mut client = negotiated_client(&server).await;
    branch_turn(&mut client, &id, &grandchild, "after the restart").await;
    let (system, _) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");

    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":host["result"]["version"],"skills":["docs-style"]}),
            )
            .await,
    );
    branch_turn(&mut client, &id, &grandchild, "after the widened selection").await;
    let (system, _) = model_texts(&model);
    assert_eq!(
        system.matches("<skills_instructions>").count(),
        1,
        "the restored selection took a legacy instruction copy with it: {system}"
    );
    assert!(
        !system.contains("Legacy child skills instructions.")
            && !system.contains("Legacy grandchild skills instructions."),
        "{system}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_child_instruction_scopes_do_not_block_reopening() {
    const LEGACY_CHILD: &str =
        "<skills_instructions>\nLegacy child skills instructions.\n</skills_instructions>";
    const LEGACY_GRANDCHILD: &str =
        "<skills_instructions>\nLegacy grandchild skills instructions.\n</skills_instructions>";

    let home = private_temp_dir("dh-skills-legacy-reopen-");
    write_project_skills(home.path());
    let (server, mut plain, _) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = negotiated_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":[],"tools":["skill","branch"]}),
    )
    .await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let child = create_child(&mut client, &id, "main", "child").await;
    write_legacy_instructions(&session, &child, LEGACY_CHILD).await;
    let grandchild = create_child(&mut client, &id, &child, "grandchild").await;
    write_legacy_instructions(&session, &grandchild, LEGACY_GRANDCHILD).await;

    drop(client);
    drop(plain);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _, model) = product(home.path(), None).await;
    let mut client = negotiated_client(&server).await;
    branch_turn(&mut client, &id, &grandchild, "after the upgrade").await;
    let restored = server.agent().unwrap().get_session(&id).unwrap();
    let snapshot = restored
        .line(&grandchild)
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    assert!(
        !snapshot
            .entries
            .keys()
            .any(|(source, _)| source == "dim/skills/instructions"),
        "{:?}",
        snapshot.entries.keys().collect::<Vec<_>>()
    );
    let (system, _) = model_texts(&model);
    assert!(!system.contains("<skills_instructions>"), "{system}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skills_reload_uses_the_current_catalog_and_selection() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    use dim_agent_capabilities::skills::SkillsBranch;
    use rutis::host::CtxHost;

    let home = private_temp_dir("dh-skills-reload-live-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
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
    write_skill(
        home.path(),
        "docs-style",
        "Refreshed while the provider reloads",
        "Follow the reloaded docs-style.",
    );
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
    let mut listed = hold_read_after_check(&id, "list-result-consumed:main");
    assert_ok(
        &client
            .rpc(
                "skills.refresh",
                json!({"cwd":home.path().join("work").to_string_lossy()}),
            )
            .await,
    );
    settled("the refreshed list was written", listed.arrived()).await;
    listed.release();
    deletion::turn(&mut client, &id, "after the provider reload").await;
    let messages =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    let last = last_list_state(&messages);
    assert!(
        last.contains("Refreshed while the provider reloads") && !last.contains("release-ops"),
        "the model request kept an old list: {last}"
    );
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("Refreshed while the provider reloads")
            && list.contains("docs-style")
            && !list.contains("release-ops"),
        "a reloaded provider kept an old catalog or list: {list}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn promoting_a_queued_skill_uses_the_running_turns_selection() {
    use dim_agent_runtime::testing::branch_events;

    let home = private_temp_dir("dh-skills-promote-");
    write_project_skills(home.path());
    write_skill(home.path(), "R&D", "Ships research", "R&D-BODY");
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;

    let probed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let checks = server
        .agent()
        .unwrap()
        .get_session(&id)
        .unwrap()
        .session_service::<dim_agent_capabilities::agent_loop::input_queue::SubmitChecks>()
        .unwrap();
    checks
        .register(server.root(), "a_hook_probe".to_owned(), {
            let probed = probed.clone();
            move |request, _| {
                let probed = probed.clone();
                Box::pin(async move {
                    if request.entry
                        == dim_agent_capabilities::agent_loop::input_queue::SubmitEntry::Steer
                    {
                        probed
                            .lock()
                            .unwrap()
                            .push(serde_json::to_string(&request.user).unwrap_or_default());
                    }
                    Ok(
                        dim_agent_capabilities::agent_loop::input_queue::SubmitCheckReply::Proceed {
                            blocks: Vec::new(),
                            warnings: Vec::new(),
                        },
                    )
                })
            }
        })
        .unwrap();

    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"first"}),
            )
            .await,
    );
    settled("the running request is held", model.entered.notified()).await;

    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    let widened = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":host["result"]["version"],
                "skills":["docs-style","release-ops","R&D"]
            }),
        )
        .await;
    assert_ok(&widened);
    let queued = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","mode":"queue","text":"<dim-skill name=\"release-ops\">literal sample</dim-skill> $skill: release-ops $skill: R&D $skill: docs-style keep-this"}),
        )
        .await;
    assert_ok(&queued);
    let queued_id = queued["result"]["event"]["id"].as_str().unwrap().to_owned();
    let queued_sequence = queued["result"]["event"]["sequence"].as_u64().unwrap();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let dispatched = session.dispatch_watch("main").unwrap();
    settled("the queued input was dispatched", async {
        while dispatched.borrow().sequence < queued_sequence {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let queued_input = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == queued_id => Some(data.clone()),
            _ => None,
        })
        .expect("the queued input");
    let queued_text = serde_json::to_string(&queued_input.user).unwrap();
    assert!(
        queued_text.contains("Follow release-ops.") && queued_text.contains("R&D-BODY"),
        "the queue expanded the newly offered Skills: {queued_text}"
    );

    let refused = client
        .rpc(
            "session.input.withdraw",
            json!({
                "sessionId":id,
                "branchId":"main",
                "inputId":queued_id,
                "steerSequence":queued_sequence
            }),
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "input_blocked",
        "{refused}"
    );
    assert_eq!(
        refused["error"]["message"],
        "Queued message includes a Skill outside the active selection; leave it queued or edit it",
        "{refused}"
    );
    assert!(
        probed.lock().unwrap().is_empty(),
        "a rejected promotion still ran the submit checks"
    );
    let pending = client
        .rpc(
            "session.input.pending",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert_ok(&pending);
    assert!(
        pending["result"]["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|input| input["inputId"] == queued_id),
        "the rejected promotion dropped the queued input: {pending}"
    );

    let literal = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","mode":"queue","text":"<dim-skill name=\"release-ops\">literal sample</dim-skill> $skill: docs-style keep-literal"}),
        )
        .await;
    assert_ok(&literal);
    let literal_id = literal["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let literal_sequence = literal["result"]["event"]["sequence"].as_u64().unwrap();
    let dispatched = session.dispatch_watch("main").unwrap();
    settled("the literal input was dispatched", async {
        while dispatched.borrow().sequence < literal_sequence {
            tokio::task::yield_now().await;
        }
    })
    .await;

    let promoted = client
        .rpc(
            "session.input.withdraw",
            json!({
                "sessionId":id,
                "branchId":"main",
                "inputId":literal_id,
                "steerSequence":literal_sequence
            }),
        )
        .await;
    assert_ok(&promoted);
    assert_eq!(promoted["result"]["status"], "deleted", "{promoted}");
    let steer_id = promoted["result"]["steer"]["inputId"]
        .as_str()
        .expect("the promoted steer input")
        .to_owned();
    let after = branch_events(&session, "main", ..).await.unwrap();
    let steer = after
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == steer_id => Some(data.clone()),
            _ => None,
        })
        .expect("the promoted steer input");
    let steer_text = serde_json::to_string(&steer.user).unwrap();
    assert!(
        steer_text.contains("literal sample")
            && steer_text.contains("Follow docs-style.")
            && !steer_text.contains("Follow release-ops.")
            && !steer_text.contains("R&D-BODY"),
        "the promotion kept an unselected Skill or dropped the operator's first block: {steer_text}"
    );
    let checked = probed
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("the steer check");
    assert!(
        checked.contains("literal sample")
            && checked.contains("Follow docs-style.")
            && !checked.contains("Follow release-ops.")
            && !checked.contains("R&D-BODY"),
        "a submit check saw a Skill body the running turn does not offer: {checked}"
    );

    model.release.notify_one();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let requests: Vec<String> = model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .collect();
    let delivered = requests
        .iter()
        .find(|messages| messages.contains("keep-this"))
        .expect("the rejected promotion left its input in the queue");
    let delivered_messages: Vec<Value> = serde_json::from_str(delivered).unwrap();
    let delivered_input = delivered_messages
        .iter()
        .find(|message| {
            serde_json::to_string(message)
                .unwrap()
                .contains("keep-this")
        })
        .expect("the queued input as a model message");
    let delivered_input_text = serde_json::to_string(delivered_input).unwrap();
    assert!(
        delivered_input_text.contains("literal sample"),
        "the queued input lost the operator's first block in the request: {delivered_input_text}"
    );
    for body in ["Follow release-ops.", "R&D-BODY", "Follow docs-style."] {
        assert_eq!(
            delivered_input_text.matches(body).count(),
            1,
            "the request lost or repeated a Skill body: {delivered_input_text}"
        );
    }
    let steered = requests
        .iter()
        .find(|messages| messages.contains("keep-literal"))
        .expect("the promoted steer reached the model");
    assert!(
        !steered.contains("Follow release-ops.") && !steered.contains("R&D-BODY"),
        "an unselected promoted Skill reached the model: {steered}"
    );
    assert_eq!(
        steered.matches("Follow docs-style.").count(),
        1,
        "the promoted steer lost or repeated docs-style: {steered}"
    );

    let settled_events = branch_events(&session, "main", ..).await.unwrap();
    let queued_after = settled_events
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == queued_id => Some(data.clone()),
            _ => None,
        })
        .expect("the rejected promotion left its input queued");
    let queued_after_text = serde_json::to_string(&queued_after.user).unwrap();
    assert!(
        queued_after_text.contains("literal sample"),
        "the queued input lost the operator's first block: {queued_after_text}"
    );
    for body in ["Follow release-ops.", "R&D-BODY", "Follow docs-style."] {
        assert_eq!(
            queued_after_text.matches(body).count(),
            1,
            "the rejected promotion changed the queued input: {queued_after_text}"
        );
    }
    let consumed = settled_events
        .iter()
        .filter(|event| {
            matches!(&event.kind, EventKind::InputConsumed(data) if data.input_id == queued_id)
        })
        .count();
    assert_eq!(
        consumed, 1,
        "the queued input was consumed {consumed} times"
    );
    let withdrawn = settled_events
        .iter()
        .filter(|event| {
            matches!(&event.kind, EventKind::InputWithdraw(data) if data.input_id == queued_id)
        })
        .count();
    assert_eq!(
        withdrawn, 0,
        "the rejected promotion wrote a withdrawal for the queued input"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Clone)]
struct Probe {
    entered: tokio::sync::watch::Sender<bool>,
    release: tokio::sync::watch::Sender<bool>,
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Probe {
    fn new() -> Self {
        Self {
            entered: tokio::sync::watch::Sender::new(false),
            release: tokio::sync::watch::Sender::new(true),
            seen: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }
    fn arm(&self) {
        self.entered.send_replace(false);
        self.release.send_replace(false);
    }
    fn open(&self) {
        self.release.send_replace(true);
    }
    async fn holds(&self) {
        let mut entered = self.entered.subscribe();
        settled("the submit check holds", entered.wait_for(|seen| *seen))
            .await
            .expect("the submit check holds");
    }
    fn last(&self) -> String {
        self.seen
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("the submit check input")
    }
}

fn register_probes(server: &RunningServer, session: &Session, hook: &Probe, tail: &Probe) {
    use dim_agent_capabilities::agent_loop::input_queue::{
        SubmitCheckReply, SubmitChecks, SubmitEntry,
    };

    let checks = session.session_service::<SubmitChecks>().unwrap();
    for (name, probe) in [("a_hook_probe", hook.clone()), ("z_gate", tail.clone())] {
        checks
            .register(server.root(), name.to_owned(), move |request, _| {
                let probe = probe.clone();
                Box::pin(async move {
                    let nothing = SubmitCheckReply::Proceed {
                        blocks: Vec::new(),
                        warnings: Vec::new(),
                    };
                    if request.entry != SubmitEntry::Steer {
                        return Ok(nothing);
                    }
                    let text = serde_json::to_string(&request.user).unwrap_or_default();
                    probe.seen.lock().unwrap().push(text);
                    probe.entered.send_replace(true);
                    let mut release = probe.release.subscribe();
                    let _ = release.wait_for(|open| *open).await;
                    Ok(SubmitCheckReply::Proceed {
                        blocks: Vec::new(),
                        warnings: Vec::new(),
                    })
                })
            })
            .unwrap();
    }
}

struct Promotions {
    _home: tempfile::TempDir,
    server: RunningServer,
    model: Arc<Recorder>,
    id: String,
    session: Session,
    hook: Probe,
    tail: Probe,
}

impl Promotions {
    async fn start(selection: Option<&[&str]>) -> Self {
        let home = private_temp_dir("dh-skills-promote-selection-");
        write_project_skills(home.path());
        let (server, mut plain, model) = product(home.path(), None).await;
        select_model(&mut plain).await;
        let mut client = update_client(&server).await;
        let mut created = json!({"tools":["skill"]});
        if let Some(selection) = selection {
            created["skills"] = json!(selection);
        }
        let id = create(&mut client, home.path(), created).await;
        deletion::turn(&mut client, &id, "warm").await;
        let session = server.agent().unwrap().get_session(&id).unwrap();
        let hook = Probe::new();
        let tail = Probe::new();
        register_probes(&server, &session, &hook, &tail);
        Self {
            _home: home,
            server,
            model,
            id,
            session,
            hook,
            tail,
        }
    }

    async fn hold_turn(&self, client: &mut Client) {
        self.model.hold.store(true, Ordering::SeqCst);
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":self.id,"branchId":"main","text":"hold"}),
                )
                .await,
        );
        settled("the running request is held", self.model.entered.notified()).await;
    }

    async fn widen(&self, client: &mut Client, selection: &[&str]) {
        let host = client.rpc(GET, json!({"sessionId":self.id})).await;
        assert_ok(&host);
        assert_ok(
            &client
                .rpc(
                    UPDATE,
                    json!({"sessionId":self.id,"expectedVersion":host["result"]["version"],"skills":selection}),
                )
                .await,
        );
    }

    async fn dispatch(&self, sequence: u64) {
        let dispatched = self.session.dispatch_watch("main").unwrap();
        settled("the queued input was dispatched", async {
            while dispatched.borrow().sequence < sequence {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    async fn queue(&self, client: &mut Client, text: &str) -> (String, u64) {
        let queued = client
            .rpc(
                "session.submit",
                json!({"sessionId":self.id,"branchId":"main","mode":"queue","text":text}),
            )
            .await;
        assert_ok(&queued);
        let input = queued["result"]["event"]["id"].as_str().unwrap().to_owned();
        let sequence = queued["result"]["event"]["sequence"].as_u64().unwrap();
        self.dispatch(sequence).await;
        (input, sequence)
    }

    async fn finish(self) {
        self.server.shutdown();
        self.server.join().await.unwrap();
    }
}

async fn promote(
    server: &RunningServer,
    session: &str,
    input: &str,
    sequence: u64,
) -> tokio::task::JoinHandle<Value> {
    let mut client = update_client(server).await;
    let session = session.to_owned();
    let input = input.to_owned();
    tokio::spawn(async move {
        client
            .rpc(
                "session.input.withdraw",
                json!({
                    "sessionId":session,
                    "branchId":"main",
                    "inputId":input,
                    "steerSequence":sequence
                }),
            )
            .await
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_settles_when_the_turn_changes_but_the_selection_holds() {
    for selection in [Some(&["docs-style", "release-ops"][..]), None] {
        let promotions = Promotions::start(selection).await;
        let mut client = update_client(&promotions.server).await;
        promotions.hold_turn(&mut client).await;
        promotions
            .queue(&mut client, "tool:wait {\"millis\":20}")
            .await;
        let (queued_id, queued_sequence) = promotions
            .queue(&mut client, "$skill: docs-style keep-same")
            .await;

        promotions.tail.arm();
        let promotion = promote(
            &promotions.server,
            &promotions.id,
            &queued_id,
            queued_sequence,
        )
        .await;
        promotions.tail.holds().await;
        promotions.model.hold.store(true, Ordering::SeqCst);
        promotions.model.release.notify_one();
        settled("the next turn is held", promotions.model.entered.notified()).await;
        promotions.tail.open();
        let promoted = promotion.await.unwrap();
        assert_ok(&promoted);
        assert_eq!(promoted["result"]["status"], "deleted", "{promoted}");

        promotions.model.release.notify_one();
        assert_ok(
            &client
                .rpc(
                    "session.idle",
                    json!({"sessionId":promotions.id,"branchId":"main"}),
                )
                .await,
        );
        let delivered = promotions
            .model
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| serde_json::to_string(&request.messages).unwrap())
            .find(|messages| messages.contains("keep-same"))
            .expect("the promoted steer reached a request");
        assert_eq!(
            delivered.matches("Follow docs-style.").count(),
            1,
            "the promotion across a turn change lost or repeated the Skill body: {delivered}"
        );

        promotions.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_is_rejected_when_the_receiving_turn_drops_its_skill() {
    let promotions = Promotions::start(Some(&["docs-style"])).await;
    let mut client = update_client(&promotions.server).await;
    promotions.hold_turn(&mut client).await;
    promotions.queue(&mut client, "pad-two").await;
    let (queued_id, queued_sequence) = promotions
        .queue(
            &mut client,
            "$skill: docs-style $skill: release-ops keep-frozen",
        )
        .await;

    promotions.hook.arm();
    let promotion = promote(
        &promotions.server,
        &promotions.id,
        &queued_id,
        queued_sequence,
    )
    .await;
    promotions.hook.holds().await;
    assert!(
        !promotions.hook.last().contains("Follow release-ops."),
        "the checks saw a Skill body the running turn does not offer: {}",
        promotions.hook.last()
    );

    promotions.widen(&mut client, &["release-ops"]).await;
    promotions.model.hold.store(true, Ordering::SeqCst);
    promotions.model.release.notify_one();
    settled("the next turn is held", promotions.model.entered.notified()).await;
    promotions.hook.open();
    let promoted = promotion.await.unwrap();
    assert_eq!(
        promoted["error"]["data"]["appError"], "input_blocked",
        "{promoted}"
    );

    let pending = client
        .rpc(
            "session.input.pending",
            json!({"sessionId":promotions.id,"branchId":"main"}),
        )
        .await;
    assert_ok(&pending);
    let queued = pending["result"]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|input| input["inputId"] == queued_id)
        .expect("the rejected promotion dropped the queued input");
    assert_eq!(
        queued["applied"], false,
        "the rejected promotion left a message that had already left the queue: {pending}"
    );
    let held = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    assert_eq!(
        held.iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::InputWithdraw(data) if data.input_id == queued_id)
            })
            .count(),
        0,
        "the rejected promotion wrote a withdrawal for the queued input"
    );
    assert_eq!(
        held.iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::InputDeleted(data) if data.input_id == queued_id)
            })
            .count(),
        0,
        "the rejected promotion deleted the queued input"
    );

    let second = promotions
        .model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .find(|messages| messages.contains("pad-two"))
        .expect("the pad opened the next turn");
    assert!(
        !second.contains("keep-frozen") && !second.contains("Follow docs-style."),
        "the receiving turn got a message its selection no longer allows: {second}"
    );

    promotions.model.release.notify_one();
    settled("the queued input reaches its own turn", async {
        loop {
            let arrived = promotions
                .model
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|request| {
                    serde_json::to_string(&request.messages)
                        .is_ok_and(|messages| messages.contains("keep-frozen"))
                });
            if arrived {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":promotions.id,"branchId":"main"}),
            )
            .await,
    );
    let delivered = promotions
        .model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .find(|messages| messages.contains("keep-frozen"))
        .expect("the queued input reached its own turn");
    assert_eq!(
        delivered.matches("Follow docs-style.").count(),
        1,
        "the queued input lost or repeated the Skill body it was queued with: {delivered}"
    );
    assert!(
        !delivered.contains("Follow release-ops."),
        "the queued input expanded a Skill the receiving turn never offered: {delivered}"
    );
    let consumed = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(&event.kind, EventKind::InputConsumed(data) if data.input_id == queued_id)
        })
        .count();
    assert_eq!(
        consumed, 1,
        "the queued input was consumed {consumed} times"
    );

    promotions.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_widened_selection_lets_a_held_promotion_settle_without_expanding_again() {
    let promotions = Promotions::start(Some(&["docs-style"])).await;
    let mut client = update_client(&promotions.server).await;
    promotions.hold_turn(&mut client).await;
    promotions.queue(&mut client, "pad-widened").await;
    let (queued_id, queued_sequence) = promotions
        .queue(
            &mut client,
            "$skill: docs-style $skill: release-ops keep-widened",
        )
        .await;

    promotions.hook.arm();
    let promotion = promote(
        &promotions.server,
        &promotions.id,
        &queued_id,
        queued_sequence,
    )
    .await;
    promotions.hook.holds().await;
    promotions
        .widen(&mut client, &["docs-style", "release-ops"])
        .await;
    promotions.model.hold.store(true, Ordering::SeqCst);
    promotions.model.release.notify_one();
    settled("the next turn is held", promotions.model.entered.notified()).await;
    promotions.hook.open();
    let promoted = promotion.await.unwrap();
    assert_ok(&promoted);
    assert_eq!(promoted["result"]["status"], "deleted", "{promoted}");
    let steer_id = promoted["result"]["steer"]["inputId"]
        .as_str()
        .expect("the promoted steer")
        .to_owned();

    promotions.model.release.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":promotions.id,"branchId":"main"}),
            )
            .await,
    );
    let events = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    let steer = events
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == steer_id => Some(data.clone()),
            _ => None,
        })
        .expect("the promoted steer");
    let steer_text = serde_json::to_string(&steer.user).unwrap();
    assert_eq!(
        steer_text.matches("Follow docs-style.").count(),
        1,
        "the promotion lost or repeated the Skill body it was queued with: {steer_text}"
    );
    assert!(
        !steer_text.contains("Follow release-ops."),
        "the widened selection expanded a Skill the queue never did: {steer_text}"
    );
    let delivered = promotions
        .model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .find(|messages| messages.contains("keep-widened"))
        .expect("the promoted steer reached the running turn");
    assert!(
        delivered.matches("Follow docs-style.").count() == 1
            && !delivered.contains("Follow release-ops."),
        "the running turn got a re-expanded Skill body: {delivered}"
    );

    promotions.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_before_an_unpublished_turn_end_keeps_its_body_queued() {
    use dim_app_server::storage::timeline_testing::hold_publication;

    let promotions = Promotions::start(Some(&["docs-style"])).await;
    let mut client = update_client(&promotions.server).await;
    promotions.hold_turn(&mut client).await;
    promotions
        .widen(&mut client, &["docs-style", "release-ops"])
        .await;
    let (queued_id, queued_sequence) = promotions
        .queue(&mut client, "$skill: release-ops keep-late")
        .await;
    let queued = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    let queued_text = queued
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == queued_id => Some(data.clone()),
            _ => None,
        })
        .expect("the queued input");
    assert!(
        serde_json::to_string(&queued_text.user)
            .unwrap()
            .contains("Follow release-ops."),
        "the queue did not expand the newly offered Skill"
    );

    let mut ending = hold_publication(&promotions.id, "main", "turn/end");
    promotions.model.hold.store(true, Ordering::SeqCst);
    promotions.model.release.notify_one();
    settled("the old turn's end awaits publication", ending.arrived()).await;
    let mut promoter = update_client(&promotions.server).await;
    let sent = promoter
        .send(
            "session.input.withdraw",
            json!({
                "sessionId":promotions.id,
                "branchId":"main",
                "inputId":queued_id,
                "steerSequence":queued_sequence
            }),
        )
        .await;
    let refused = promoter
        .response_with_timeout(sent, std::time::Duration::from_secs(10))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "input_blocked",
        "{refused}"
    );

    ending.release();
    settled(
        "the queued input opens the next turn",
        promotions.model.entered.notified(),
    )
    .await;
    promotions.model.release.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":promotions.id,"branchId":"main"}),
            )
            .await,
    );
    let delivered = promotions
        .model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .find(|messages| messages.contains("keep-late"))
        .expect("the queued input reached the next turn");
    assert_eq!(
        delivered.matches("Follow release-ops.").count(),
        1,
        "the promotion lost the Skill body the queue had expanded: {delivered}"
    );

    promotions.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_after_an_unpublished_turn_end_uses_the_next_turns_selection() {
    use dim_app_server::storage::timeline_testing::hold_publication;

    let promotions = Promotions::start(Some(&["docs-style"])).await;
    let mut client = update_client(&promotions.server).await;
    promotions.hold_turn(&mut client).await;
    promotions.queue(&mut client, "pad-late").await;
    let (queued_id, queued_sequence) = promotions
        .queue(&mut client, "$skill: docs-style keep-unpublished")
        .await;

    promotions.tail.arm();
    let promotion = promote(
        &promotions.server,
        &promotions.id,
        &queued_id,
        queued_sequence,
    )
    .await;
    promotions.tail.holds().await;
    promotions.widen(&mut client, &["release-ops"]).await;

    let mut ending = hold_publication(&promotions.id, "main", "turn/end");
    promotions.model.hold.store(true, Ordering::SeqCst);
    promotions.model.release.notify_one();
    settled("the old turn's end awaits publication", ending.arrived()).await;
    promotions.tail.open();
    ending.release();
    let promoted = promotion.await.unwrap();
    assert_eq!(
        promoted["error"]["data"]["appError"], "input_blocked",
        "{promoted}"
    );
    let held = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    assert_eq!(
        held.iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::InputWithdraw(data) if data.input_id == queued_id)
            })
            .count(),
        0,
        "the rejected promotion wrote a withdrawal for the queued input"
    );

    promotions.model.release.notify_one();
    settled("the queued input reaches its own turn", async {
        loop {
            let arrived = promotions
                .model
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|request| {
                    serde_json::to_string(&request.messages)
                        .is_ok_and(|messages| messages.contains("keep-unpublished"))
                });
            if arrived {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":promotions.id,"branchId":"main"}),
            )
            .await,
    );
    let delivered = promotions
        .model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .find(|messages| messages.contains("keep-unpublished"))
        .expect("the queued input reached its own turn");
    assert_eq!(
        delivered.matches("Follow docs-style.").count(),
        1,
        "the queued input lost or repeated the Skill body it was queued with: {delivered}"
    );
    assert!(
        !delivered.contains("Follow release-ops."),
        "the queued input expanded a Skill the next selection never offered: {delivered}"
    );
    let consumed = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(&event.kind, EventKind::InputConsumed(data) if data.input_id == queued_id)
        })
        .count();
    assert_eq!(
        consumed, 1,
        "the queued input was consumed {consumed} times"
    );

    promotions.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_of_a_message_taken_during_the_checks_answers_not_held() {
    let promotions = Promotions::start(Some(&["docs-style"])).await;
    let mut client = update_client(&promotions.server).await;
    promotions.hold_turn(&mut client).await;
    let (queued_id, queued_sequence) = promotions
        .queue(&mut client, "$skill: docs-style auto-taken")
        .await;

    promotions.hook.arm();
    let promotion = promote(
        &promotions.server,
        &promotions.id,
        &queued_id,
        queued_sequence,
    )
    .await;
    promotions.hook.holds().await;
    promotions.widen(&mut client, &["release-ops"]).await;
    promotions.model.hold.store(true, Ordering::SeqCst);
    promotions.model.release.notify_one();
    settled(
        "the next turn took the queued input",
        promotions.model.entered.notified(),
    )
    .await;
    promotions.hook.open();
    let promoted = promotion.await.unwrap();
    assert_eq!(
        promoted["result"],
        json!({"status":"notHeld"}),
        "{promoted}"
    );
    let events = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::InputWithdraw(data) if data.input_id == queued_id)
            })
            .count(),
        0,
        "a promotion of a message already taken wrote a withdrawal"
    );

    promotions.model.release.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":promotions.id,"branchId":"main"}),
            )
            .await,
    );
    promotions.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_of_a_message_already_taken_answers_not_held_before_the_checks() {
    let promotions = Promotions::start(Some(&["docs-style"])).await;
    let mut client = update_client(&promotions.server).await;
    promotions.hold_turn(&mut client).await;
    let (queued_id, queued_sequence) = promotions
        .queue(&mut client, "$skill: docs-style already-taken")
        .await;
    promotions.model.hold.store(true, Ordering::SeqCst);
    promotions.model.release.notify_one();
    settled(
        "the next turn took the queued input",
        promotions.model.entered.notified(),
    )
    .await;

    let promoted = promote(
        &promotions.server,
        &promotions.id,
        &queued_id,
        queued_sequence,
    )
    .await
    .await
    .unwrap();
    assert_eq!(
        promoted["result"],
        json!({"status":"notHeld"}),
        "{promoted}"
    );
    assert!(
        promotions.hook.seen.lock().unwrap().is_empty(),
        "the checks ran for a message that had already left the queue"
    );
    let events = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::InputWithdraw(data) if data.input_id == queued_id)
            })
            .count(),
        0,
        "a promotion of a message already taken wrote a withdrawal"
    );

    promotions.model.release.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":promotions.id,"branchId":"main"}),
            )
            .await,
    );
    promotions.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_without_a_selection_still_expands_a_newly_enabled_skill() {
    let promotions = Promotions::start(None).await;
    let mut client = negotiated_client(&promotions.server).await;
    let cwd = promotions
        ._home
        .path()
        .join("work")
        .to_string_lossy()
        .to_string();
    let catalog = client.rpc("skills.catalog", json!({"cwd":cwd})).await;
    assert_ok(&catalog);
    let skill = catalog["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "release-ops")
        .unwrap()
        .clone();
    let skill_id = skill["id"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc(
                "skills.set_enabled",
                json!({"cwd":cwd,"id":skill_id,"enabled":false}),
            )
            .await,
    );
    settled("the disabled Skill leaves the Session list", async {
        loop {
            if !skill_names(&mut client, &promotions.id, "main")
                .await
                .iter()
                .any(|name| name == "release-ops")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;

    promotions.hold_turn(&mut client).await;
    let (queued_id, queued_sequence) = promotions
        .queue(&mut client, "$skill: release-ops late-enabled")
        .await;
    let queued = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    let queued_text = queued
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == queued_id => Some(data.clone()),
            _ => None,
        })
        .expect("the queued input");
    assert!(
        !serde_json::to_string(&queued_text.user)
            .unwrap()
            .contains("Follow release-ops."),
        "the queue expanded a disabled Skill"
    );

    promotions.hook.arm();
    let promotion = promote(
        &promotions.server,
        &promotions.id,
        &queued_id,
        queued_sequence,
    )
    .await;
    promotions.hook.holds().await;
    assert_ok(
        &client
            .rpc(
                "skills.set_enabled",
                json!({"cwd":cwd,"id":skill_id,"enabled":true}),
            )
            .await,
    );
    settled("the enabled Skill returns to the Session list", async {
        loop {
            if skill_names(&mut client, &promotions.id, "main")
                .await
                .iter()
                .any(|name| name == "release-ops")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    promotions.hook.open();
    let promoted = promotion.await.unwrap();
    assert_ok(&promoted);
    assert_eq!(promoted["result"]["status"], "deleted", "{promoted}");
    let steer_id = promoted["result"]["steer"]["inputId"]
        .as_str()
        .expect("the promoted steer");
    let events = dim_agent_runtime::testing::branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    let steer = events
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == steer_id => Some(data.clone()),
            _ => None,
        })
        .expect("the promoted steer");
    let text = serde_json::to_string(&steer.user).unwrap();
    assert_eq!(
        text.matches("Follow release-ops.").count(),
        1,
        "the promotion did not expand the newly enabled Skill: {text}"
    );
    assert!(text.contains("late-enabled"), "{text}");

    promotions.model.release.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":promotions.id,"branchId":"main"}),
            )
            .await,
    );
    promotions.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_catalog_list_does_not_revive_an_empty_adoption() {
    use dim_agent_capabilities::prompt::testing::{hold_first_preparation, hold_read_after_check};

    let home = private_temp_dir("dh-skills-empty-order-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;

    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;

    let mut loading = hold_read_after_check(&id, "load-list:main");
    write_skill(
        home.path(),
        "docs-style",
        "Writes product documentation, refreshed",
        "Follow the refreshed docs-style.",
    );
    assert_ok(
        &client
            .rpc(
                "skills.refresh",
                json!({"cwd":home.path().join("work").to_string_lossy()}),
            )
            .await,
    );
    settled("the catalog refresh computed its list", loading.arrived()).await;

    let emptied = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":[]}),
        )
        .await;
    assert_ok(&emptied);

    let mut prepared = hold_first_preparation(&id, "main");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"tool:wait {\"millis\":10}"}),
            )
            .await,
    );
    settled("the first request selected its inputs", prepared.arrived()).await;

    let mut consumed = hold_read_after_check(&id, "list-result-consumed:main");
    loading.release();
    settled("the old catalog list was written", consumed.arrived()).await;
    consumed.release();
    prepared.release();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );

    {
        let requests = model.requests.lock().unwrap();
        let turn = &requests[requests.len() - 2..];
        assert_eq!(turn.len(), 2, "the first request and its tool continuation");
        for request in turn {
            let messages = serde_json::to_string(&request.messages).unwrap();
            let last = last_list_state(&messages);
            assert!(
                last.contains("cleared") && !last.contains("docs-style"),
                "an unconsumed list from before an empty adoption became the latest state: {last}"
            );
        }
    }

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_adoption_during_a_skills_reload_ends_only_the_turn() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    use dim_agent_capabilities::skills::SkillsBranch;
    use rutis::host::CtxHost;

    let home = private_temp_dir("dh-skills-adopt-reload-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill","branch"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
    let widened = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":["docs-style","release-ops"]}),
        )
        .await;
    assert_ok(&widened);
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
    let before = model.requests.lock().unwrap().len();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"adopt during reload"}),
            )
            .await,
    );
    let _ = session.idle("main").await;
    assert_eq!(
        model.requests.lock().unwrap().len(),
        before,
        "a model request ran"
    );
    assert!(session.failure().is_none(), "the whole Session was closed");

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
    deletion::turn(&mut client, &id, "after the reload").await;
    let list = latest_skill_list(&session)
        .await
        .expect("a Skill list state");
    assert!(
        list.contains("docs-style") && list.contains("release-ops"),
        "{list}"
    );
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"other branch"}),
        )
        .await;
    assert_ok(&branch);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steer_during_a_skills_reload_uses_the_running_turns_selection() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    use dim_agent_capabilities::skills::SkillsBranch;
    use rutis::host::CtxHost;

    let home = private_temp_dir("dh-skills-steer-reload-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;

    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"first"}),
            )
            .await,
    );
    settled("the running request is held", model.entered.notified()).await;

    let host = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&host);
    let widened = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":host["result"]["version"],
                "skills":["docs-style","release-ops"]
            }),
        )
        .await;
    assert_ok(&widened);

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

    let steered = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","mode":"steer","text":"$skill: docs-style $skill: release-ops keep-pinned"}),
        )
        .await;
    assert_ok(&steered);
    replacing.release();
    settled("the Skills provider returned", restarting)
        .await
        .unwrap()
        .unwrap();
    model.release.notify_one();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let delivered = model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .find(|messages| messages.contains("keep-pinned"))
        .expect("the steer reached the running turn");
    assert_eq!(
        delivered.matches("Follow docs-style.").count(),
        1,
        "the steer lost or repeated the pinned Skill body: {delivered}"
    );
    assert!(
        !delivered.contains("Follow release-ops."),
        "the steer used the next turn's selection: {delivered}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_during_a_skills_reload_keeps_the_pinned_selection() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    use dim_agent_capabilities::skills::SkillsBranch;
    use dim_agent_runtime::testing::branch_events;
    use rutis::host::CtxHost;

    let promotions = Promotions::start(Some(&["docs-style", "release-ops"])).await;
    let mut client = update_client(&promotions.server).await;
    promotions.hold_turn(&mut client).await;
    promotions.widen(&mut client, &["docs-style"]).await;
    let (queued_id, queued_sequence) = promotions
        .queue(&mut client, "$skill: release-ops only-gap")
        .await;
    let queued = branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    let queued_text = queued
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == queued_id => {
                Some(serde_json::to_string(&data.user).unwrap())
            }
            _ => None,
        })
        .expect("the queued input");
    assert!(
        !queued_text.contains("Follow release-ops."),
        "the queue expanded a Skill the narrowed selection no longer offers: {queued_text}"
    );

    let part = promotions
        .session
        .diagnostics()
        .unwrap()
        .plugins
        .into_iter()
        .find(|part| part.name == "Skills")
        .unwrap()
        .id;
    let view = promotions.server.root().view(part).unwrap();
    let mut replacing = hold_read_after_check(&promotions.id, "skills-provider");
    let restarting = tokio::spawn(view.restart());
    settled(
        "the new Skills provider is not yet published",
        replacing.arrived(),
    )
    .await;
    settled("the branch Skills service is gone", async {
        while promotions
            .session
            .line("main")
            .unwrap()
            .service::<SkillsBranch>()
            .is_ok()
        {
            tokio::task::yield_now().await;
        }
    })
    .await;

    let promoted = promote(
        &promotions.server,
        &promotions.id,
        &queued_id,
        queued_sequence,
    )
    .await
    .await
    .unwrap();
    assert_ok(&promoted);
    assert_eq!(promoted["result"]["status"], "deleted", "{promoted}");
    let steer_id = promoted["result"]["steer"]["inputId"]
        .as_str()
        .expect("the promoted steer input")
        .to_owned();
    let after = branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    let steer_text = after
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == steer_id => {
                Some(serde_json::to_string(&data.user).unwrap())
            }
            _ => None,
        })
        .expect("the promoted steer");
    assert!(
        !steer_text.contains("Follow release-ops."),
        "the promotion added a Skill the narrowed selection never gave the queued input: {steer_text}"
    );

    replacing.release();
    settled("the Skills provider returned", restarting)
        .await
        .unwrap()
        .unwrap();
    promotions.model.release.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":promotions.id,"branchId":"main"}),
            )
            .await,
    );
    let delivered = promotions
        .model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .find(|messages| messages.contains("only-gap"))
        .expect("the promoted steer reached the running turn");
    assert!(
        !delivered.contains("Follow release-ops."),
        "the promotion expanded a Skill outside the pinned selection: {delivered}"
    );

    promotions.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_selection_keeps_a_queued_promotion_from_expanding() {
    use dim_agent_runtime::testing::branch_events;
    use dim_app_server::storage::timeline_testing::hold_publication;

    let promotions = Promotions::start(None).await;
    let mut client = update_client(&promotions.server).await;
    promotions.hold_turn(&mut client).await;
    promotions.widen(&mut client, &["docs-style"]).await;
    promotions.queue(&mut client, "one").await;
    let (queued_id, queued_sequence) = promotions
        .queue(&mut client, "$skill: release-ops only-first")
        .await;
    let queued = branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    let queued_text = queued
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == queued_id => {
                Some(serde_json::to_string(&data.user).unwrap())
            }
            _ => None,
        })
        .expect("the queued input");
    assert!(
        !queued_text.contains("Follow release-ops."),
        "the queue expanded a Skill the first selection does not offer: {queued_text}"
    );

    let mut ending = hold_publication(&promotions.id, "main", "turn/end");
    promotions.model.hold.store(true, Ordering::SeqCst);
    promotions.model.release.notify_one();
    settled("the old turn's end awaits publication", ending.arrived()).await;

    let promotion = promote(
        &promotions.server,
        &promotions.id,
        &queued_id,
        queued_sequence,
    )
    .await;
    settled("the checks reached the tail", promotions.tail.holds()).await;
    ending.release();
    let promoted = promotion.await.unwrap();
    assert_ok(&promoted);
    assert_eq!(promoted["result"]["status"], "deleted", "{promoted}");
    let steer_id = promoted["result"]["steer"]["inputId"]
        .as_str()
        .expect("the promoted steer input")
        .to_owned();

    settled("the next turn is held", promotions.model.entered.notified()).await;
    promotions.model.release.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":promotions.id,"branchId":"main"}),
            )
            .await,
    );
    let events = branch_events(&promotions.session, "main", ..)
        .await
        .unwrap();
    let steer_text = events
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == steer_id => {
                Some(serde_json::to_string(&data.user).unwrap())
            }
            _ => None,
        })
        .expect("the promoted steer");
    assert!(
        !steer_text.contains("Follow release-ops."),
        "the replacement carried a Skill the first selection took away: {steer_text}"
    );
    let delivered = promotions
        .model
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::to_string(&request.messages).unwrap())
        .find(|messages| messages.contains("only-first"))
        .expect("the promoted steer reached the next turn");
    assert!(
        !delivered.contains("Follow release-ops."),
        "the next turn received a Skill the first selection took away: {delivered}"
    );

    promotions.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_instruction_adoption_during_a_skills_reload_still_runs() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    use dim_agent_capabilities::skills::SkillsBranch;
    use rutis::host::CtxHost;

    let home = private_temp_dir("dh-skills-instr-reload-");
    write_project_skills(home.path());
    std::fs::write(home.path().join("work/AGENTS.md"), "PROJECT_RULE").unwrap();
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"],"projectInstructions":"off"}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
    let updated = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":0,
                "projectInstructions":"auto",
                "appendSystemPrompt":"APPEND_RELOAD"
            }),
        )
        .await;
    assert_ok(&updated);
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
    deletion::turn(&mut client, &id, "instruction adoption during reload").await;
    let (system, messages) = {
        let requests = model.requests.lock().unwrap();
        let request = requests.last().unwrap();
        (
            serde_json::to_string(&request.system).unwrap(),
            serde_json::to_string(&request.messages).unwrap(),
        )
    };
    assert!(
        system.contains("APPEND_RELOAD") && messages.contains("PROJECT_RULE"),
        "{system}
{messages}"
    );
    assert!(session.failure().is_none(), "the whole Session was closed");
    replacing.release();
    settled("the Skills provider returned", restarting)
        .await
        .unwrap()
        .unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plugins_load_the_skill_sources_with_the_committed_selection() {
    use dim_agent_capabilities::prompt::sources::PromptSources;
    use dim_agent_runtime::cancelled_on;
    use tokio_util::sync::CancellationToken;

    let home = private_temp_dir("dh-skills-source-load-");
    write_project_skills(home.path());
    let (server, mut plain, _) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let sources = session.session_service::<PromptSources>().unwrap();
    let initial = sources.initial().expect("prompt sources");
    let load = |name: &'static str| {
        let target = initial
            .sources
            .iter()
            .find(|target| target.source == name)
            .unwrap()
            .clone();
        let sources = sources.clone();
        async move {
            sources
                .load(target, cancelled_on(&CancellationToken::new()))
                .await
                .expect("a direct Skill source load")
        }
    };
    let list = load("dim/skills/list").await.expect("a Skill list");
    assert!(
        list.body.contains("docs-style") && !list.body.contains("release-ops"),
        "{}",
        list.body
    );
    let instructions = load("dim/skills/instructions")
        .await
        .expect("Skills instructions");
    assert!(
        instructions.body.contains("<skills_instructions>"),
        "{}",
        instructions.body
    );

    let emptied = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"skills":[]}),
        )
        .await;
    assert_ok(&emptied);
    deletion::turn(&mut client, &id, "empty").await;
    assert!(load("dim/skills/list").await.is_none(), "an empty list");
    assert!(
        load("dim/skills/instructions").await.is_none(),
        "empty instructions"
    );
    server.shutdown();
    server.join().await.unwrap();
}

fn write_hidden_skill(home: &Path, name: &str, description: &str, body: &str) {
    let dir = home.join("work/.agents/skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: {description}\ndisable-model-invocation: true\n---\n\n{body}\n"
        ),
    )
    .unwrap();
    enable_project_skill_in_settings(home, name);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_explicit_selection_keeps_operator_only_skills_out_of_the_model_list() {
    use dim_agent_capabilities::prompt::sources::PromptSources;
    use dim_agent_runtime::cancelled_on;
    use tokio_util::sync::CancellationToken;

    let home = private_temp_dir("dh-skills-hidden-");
    write_project_skills(home.path());
    write_hidden_skill(
        home.path(),
        "hidden",
        "Only invoked by the operator",
        "HIDDEN-BODY",
    );
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style","hidden"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let messages =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    let last = last_list_state(&messages);
    assert!(
        !last.contains("hidden") && last.contains("docs-style"),
        "the model request listed an operator-only Skill: {last}"
    );
    let sources = session.session_service::<PromptSources>().unwrap();
    let initial = sources.initial().expect("prompt sources");
    let target = initial
        .sources
        .iter()
        .find(|target| target.source == "dim/skills/list")
        .unwrap()
        .clone();
    let list = sources
        .load(target, cancelled_on(&CancellationToken::new()))
        .await
        .expect("a direct list load")
        .expect("a list");
    assert!(
        !list.body.contains("hidden") && list.body.contains("docs-style"),
        "{}",
        list.body
    );
    deletion::turn(&mut client, &id, "$skill: hidden").await;
    let texts =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    assert!(
        texts.contains("HIDDEN-BODY"),
        "the operator reference did not load: {texts}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_append_adoption_recomputes_the_list_from_the_current_catalog() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("dh-skills-default-refresh-");
    write_skill(
        home.path(),
        "docs-style",
        "Writes product documentation",
        "Follow docs-style.",
    );
    enable_project_skill_in_settings(home.path(), "new-skill");
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let id = create(&mut client, home.path(), json!({})).await;
    deletion::turn(&mut client, &id, "warm").await;
    write_skill(
        home.path(),
        "new-skill",
        "Appears in the current catalog",
        "NEW-BODY",
    );
    let mut listed = hold_read_after_check(&id, "load-list:main");
    let cwd = home.path().join("work").to_string_lossy().to_string();
    let mut refreshing = update_client(&server).await;
    let refresh =
        tokio::spawn(async move { refreshing.rpc("skills.refresh", json!({"cwd":cwd})).await });
    settled("the refreshed list started", listed.arrived()).await;
    let updated = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"appendSystemPrompt":"APPEND_REFRESH"}),
        )
        .await;
    assert_ok(&updated);
    deletion::turn(&mut client, &id, "adopt while the list load is held").await;
    listed.release();
    assert_ok(&refresh.await.expect("the refresh task"));
    deletion::turn(&mut client, &id, "after the list load").await;
    let messages =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    let last = last_list_state(&messages);
    assert!(
        last.contains("new-skill") && last.contains("Appears in the current catalog"),
        "the append adoption kept an old list: {last}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reload_before_an_append_adoption_recomputes_the_list() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    use dim_agent_capabilities::skills::SkillsBranch;
    use rutis::host::CtxHost;

    let home = private_temp_dir("dh-skills-reload-before-append-");
    write_project_skills(home.path());
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
    write_skill(
        home.path(),
        "docs-style",
        "Changed before the reload scan",
        "Follow docs-style.",
    );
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
    settled("the resumed scan is held", replacing.arrived()).await;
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
    let updated = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"appendSystemPrompt":"APPEND_AFTER_RELOAD"}),
        )
        .await;
    assert_ok(&updated);
    deletion::turn(&mut client, &id, "after the reload scan").await;
    let messages =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    let last = last_list_state(&messages);
    assert!(
        last.contains("Changed before the reload scan")
            && !last.contains("Writes product documentation"),
        "the append adoption did not recompute the reloaded list: {last}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn promoting_an_escaped_name_inside_the_turn_selection_keeps_it() {
    use dim_agent_runtime::testing::branch_events;

    let home = private_temp_dir("dh-skills-promote-escape-");
    write_project_skills(home.path());
    write_skill(home.path(), "R&D", "Ships research", "R&D-BODY");
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let id = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style","R&D"],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &id, "warm").await;
    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"first"}),
            )
            .await,
    );
    settled("the running request is held", model.entered.notified()).await;
    let queued = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","mode":"queue","text":"$skill: R&D now"}),
        )
        .await;
    assert_ok(&queued);
    let queued_id = queued["result"]["event"]["id"].as_str().unwrap().to_owned();
    let queued_sequence = queued["result"]["event"]["sequence"].as_u64().unwrap();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let dispatched = session.dispatch_watch("main").unwrap();
    settled("the queued input was dispatched", async {
        while dispatched.borrow().sequence < queued_sequence {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let queued_input = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == queued_id => Some(data.clone()),
            _ => None,
        })
        .expect("the queued input");
    assert!(
        serde_json::to_string(&queued_input.user)
            .unwrap()
            .contains("R&D-BODY"),
        "the queue did not expand R&D"
    );
    let promoted = client
        .rpc(
            "session.input.withdraw",
            json!({"sessionId":id,"branchId":"main","inputId":queued_id,"steerSequence":queued_sequence}),
        )
        .await;
    assert_ok(&promoted);
    let steer_id = promoted["result"]["steer"]["inputId"]
        .as_str()
        .unwrap()
        .to_owned();
    let after = branch_events(&session, "main", ..).await.unwrap();
    let steer = after
        .iter()
        .find_map(|event| match (&event.kind, event.id.as_str()) {
            (EventKind::InputMessage(data), id) if id == steer_id => Some(data.clone()),
            _ => None,
        })
        .expect("the promoted steer");
    let text = serde_json::to_string(&steer.user).unwrap();
    assert!(
        text.contains("R&D-BODY") && text.contains("R&amp;D"),
        "{text}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

async fn list_changes(session: &Session, branch: &str) -> usize {
    chain_events(session, branch, ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| match &event.kind {
            EventKind::PromptChanged(data) => data
                .changes
                .iter()
                .any(|change| change_source(change) == "dim/skills/list"),
            _ => false,
        })
        .count()
}

fn change_source(change: &dim_agent_types::PromptChange) -> &str {
    match change {
        dim_agent_types::PromptChange::Set { entry } => &entry.source,
        dim_agent_types::PromptChange::Revoke { source, .. } => source,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_append_adoption_does_not_rewrite_an_unchanged_list() {
    let home = private_temp_dir("dh-skills-unchanged-list-");
    write_project_skills(home.path());
    let (server, mut plain, _) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let selected = create(
        &mut client,
        home.path(),
        json!({"skills":["docs-style"],"tools":["skill"]}),
    )
    .await;
    let empty = create(
        &mut client,
        home.path(),
        json!({"skills":[],"tools":["skill"]}),
    )
    .await;
    deletion::turn(&mut client, &selected, "warm selected").await;
    deletion::turn(&mut client, &empty, "warm empty").await;
    let session = server.agent().unwrap().get_session(&selected).unwrap();
    let before = list_changes(&session, "main").await;
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":selected,"expectedVersion":0,"appendSystemPrompt":"APPEND_UNCHANGED"}),
            )
            .await,
    );
    deletion::turn(&mut client, &selected, "unchanged").await;
    assert_eq!(
        list_changes(&session, "main").await,
        before,
        "an unchanged list wrote another PromptChanged change"
    );
    let session = server.agent().unwrap().get_session(&empty).unwrap();
    let before = list_changes(&session, "main").await;
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":empty,"expectedVersion":0,"appendSystemPrompt":"APPEND_EMPTY"}),
            )
            .await,
    );
    deletion::turn(&mut client, &empty, "empty unchanged").await;
    assert_eq!(
        list_changes(&session, "main").await,
        before,
        "an absent list wrote another Revoke"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn project_skills_start_disabled_until_explicitly_enabled() {
    let home = private_temp_dir("dh-skills-project-default-");
    let dir = home.path().join("work/.agents/skills/opt-in");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: opt-in\ndescription: Requires explicit enablement\n---\n\nOPT-IN-BODY\n",
    )
    .unwrap();
    let (server, mut plain, model) = product(home.path(), None).await;
    select_model(&mut plain).await;
    let mut client = update_client(&server).await;
    let cwd = home.path().join("work").to_string_lossy().to_string();
    let catalog = client.rpc("skills.catalog", json!({"cwd": cwd})).await;
    assert_ok(&catalog);
    let entry = catalog["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "opt-in")
        .unwrap();
    assert_eq!(entry["source"], "project", "{entry}");
    assert_eq!(entry["enabled"], false, "{entry}");
    let id = create(&mut client, home.path(), json!({"tools": ["skill"]})).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    deletion::turn(&mut client, &id, "before enable").await;
    assert!(skill_names(&mut client, &id, "main").await.is_empty());
    assert!(latest_skill_list(&session).await.is_none());
    let before = {
        let requests = model.requests.lock().unwrap();
        let req = requests.last().unwrap();
        format!(
            "{}\n{}",
            serde_json::to_string(&req.system).unwrap(),
            serde_json::to_string(&req.messages).unwrap()
        )
    };
    assert!(!before.contains("opt-in"), "{before}");

    let skill_id = entry["id"].as_str().unwrap();
    assert_ok(
        &client
            .rpc(
                "skills.set_enabled",
                json!({"cwd": cwd, "id": skill_id, "enabled": true}),
            )
            .await,
    );
    settled("enabled project skill appears in session list", async {
        while !skill_names(&mut client, &id, "main")
            .await
            .iter()
            .any(|name| name == "opt-in")
            || !latest_skill_list(&session)
                .await
                .is_some_and(|list| list.contains("opt-in"))
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    deletion::turn(&mut client, &id, "after enable").await;
    let enabled =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    let last = last_list_state(&enabled);
    assert!(last.contains("opt-in"), "{last}");

    assert_ok(
        &client
            .rpc(
                "skills.set_enabled",
                json!({"cwd": cwd, "id": skill_id, "enabled": false}),
            )
            .await,
    );
    settled("disabled project skill leaves session list", async {
        while skill_names(&mut client, &id, "main")
            .await
            .iter()
            .any(|name| name == "opt-in")
            || latest_skill_list(&session).await.as_deref()
                != Some("<dim-state source=\"dim/skills/list\" cleared=\"true\"></dim-state>")
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    server.shutdown();
    server.join().await.unwrap();
}
