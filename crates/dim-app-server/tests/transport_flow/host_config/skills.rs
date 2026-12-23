use super::*;

const SKILLS_FEATURE: &str = "session.host_config.skills";

fn write_project_skills(home: &Path) {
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
    }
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

async fn skill_names(client: &mut Client, session: &str, branch: &str) -> Vec<String> {
    let listed = client
        .rpc(
            "session.skills",
            json!({"sessionId":session,"branchId":branch}),
        )
        .await;
    assert_ok(&listed);
    let mut names: Vec<String> = listed["result"]["skills"]
        .as_array()
        .unwrap_or_else(|| panic!("{listed}"))
        .iter()
        .map(|skill| skill["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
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

    let selected = create(&mut client, home.path(), json!({"skills":["docs-style"]})).await;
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
    deletion::turn(&mut client, &selected, "$skill: release-ops").await;
    let (_, messages) = model_texts(&model);
    assert!(
        !messages.contains("<dim-skill name=\\\"release-ops\\\">"),
        "{messages}"
    );
    deletion::turn(&mut client, &selected, "$skill: docs-style").await;
    let (_, messages) = model_texts(&model);
    assert!(
        messages.contains("<dim-skill name=\\\"docs-style\\\">"),
        "{messages}"
    );

    let none = create(&mut client, home.path(), json!({"skills":[]})).await;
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
async fn a_selection_survives_branches_forks_and_restarts() {
    let home = private_temp_dir("dh-skills-");
    write_project_skills(home.path());
    let (server, mut client, _) = product(home.path(), None).await;
    select_model(&mut client).await;
    let id = create(&mut client, home.path(), json!({"skills":["docs-style"]})).await;
    let line = json!({"sessionId":id,"branchId":"main"});
    let at = client.rpc("session.idle", line).await["result"]["sequence"].clone();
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

    let (server, _, _) = product(home.path(), None).await;
    let mut restarted_client = negotiated_client(&server).await;
    for key in [&id, &fork_id] {
        assert_eq!(
            skill_names(&mut restarted_client, key, "main").await,
            ["docs-style"]
        );
        let config = restarted_client.rpc(GET, json!({"sessionId":key})).await;
        assert_eq!(config["result"]["skills"], json!(["docs-style"]));
    }
    server.shutdown();
    server.join().await.unwrap();
}
