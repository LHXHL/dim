use super::*;

async fn restore_and_fork(postgres: Option<PathBuf>) {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), postgres.clone()).await;
    let id = create_host(&mut client, home.path()).await;
    deletion::turn(&mut client, &id, "before-fork").await;
    let line = json!({"sessionId":id,"branchId":"main"});
    let before = client.rpc("session.idle", line.clone()).await["result"]["sequence"].clone();
    let change = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":0,
                "tools":["member_approval_allow","member_approval_reject","read"],
                "appendSystemPrompt":"NEW_HOST"
            }),
        )
        .await;
    assert_ok(&change);
    let updated = change["result"].clone();
    deletion::turn(&mut client, &id, "after-fork").await;
    let after = client.rpc("session.idle", line).await["result"]["sequence"].clone();
    let mut forks = Vec::new();
    for at in [before, after] {
        let reply = client
            .rpc("session.fork", json!({"sessionId":id,"at":at}))
            .await;
        assert_ok(&reply);
        forks.push(reply["result"]["sessionId"].as_str().unwrap().to_owned());
    }
    let original = json!({"version":0,"tools":["glob"],"appendSystemPrompt":"OLD_HOST"});
    for (key, state) in forks.iter().zip([&original, &updated]) {
        let read = client.rpc(GET, json!({"sessionId":key})).await;
        assert_eq!(&read["result"], state, "{read}");
    }
    let isolated = client
        .rpc(
            UPDATE,
            json!({"sessionId":forks[1],"expectedVersion":updated["version"],
        "tools":[],"appendSystemPrompt":"ISOLATED_HOST"}),
        )
        .await;
    assert_ok(&isolated);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(home.path(), postgres).await;
    for (key, state) in [
        (&id, &updated),
        (&forks[0], &original),
        (&forks[1], &isolated["result"]),
    ] {
        let read = client.rpc(GET, json!({"sessionId":key})).await;
        assert_eq!(&read["result"], state, "{read}");
        deletion::turn(&mut client, key, "restored").await;
        let session = server.agent().unwrap().get_session(key).unwrap();
        let events = chain_events(&session, "main", ..).await.unwrap();
        let mut latest = 0;
        let mut adopted = 0;
        for event in events {
            let EventKind::Extension(extension) = &event.kind else {
                continue;
            };
            match extension.key() {
                "host-config/updated" => latest = event.sequence,
                "host-config/adopted" => {
                    assert!(event.sequence > latest && latest > adopted);
                    assert_eq!(extension.data()["version"], latest);
                    adopted = latest;
                }
                _ => {}
            }
        }
        assert_eq!(latest, state["version"].as_u64().unwrap());
        assert_eq!(adopted, latest);
        let requests = model.requests.lock().unwrap();
        let request = requests.last().unwrap();
        let tools: Vec<_> = state["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        assert_eq!(
            serde_json::to_string(&request.system)
                .unwrap()
                .contains("<dim-agent-approval>:"),
            key == &id
        );
        let append = state["appendSystemPrompt"].as_str().unwrap();
        assert_request(
            request,
            key,
            &tools,
            append,
            if append == "OLD_HOST" {
                "NEW_HOST"
            } else {
                "OLD_HOST"
            },
        );
        assert!(
            serde_json::to_string(&request.messages)
                .unwrap()
                .contains("before-fork")
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_restores_independent_host_config_at_fork_cuts() {
    restore_and_fork(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_restores_independent_host_config_at_fork_cuts() {
    restore_and_fork(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_publication_and_storage_failure_never_acknowledge_an_update() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let publication = session.publication("main").unwrap();
    let db = rusqlite::Connection::open(home.path().join("native/dimcode.sqlite")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let pending = client
        .send(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"tools":[]}),
        )
        .await;
    settled("host update is waiting for storage", async {
        while !publication.has_pending() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(
        dim_agent_capabilities::host_config::get(&session)
            .unwrap()
            .version,
        0
    );
    server.restart("Rpc").await.unwrap();
    assert_eq!(
        client.response(pending).await["error"]["data"]["appError"],
        "operation_interrupted"
    );
    db.execute_batch("COMMIT").unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let mut dispatched = session.dispatch_watch("main").unwrap();
    let version = settled("the committed host update is visible", async {
        loop {
            let version = dim_agent_capabilities::host_config::get(&session)
                .unwrap()
                .version;
            if version > 0 {
                break version;
            }
            dispatched.changed().await.unwrap();
        }
    })
    .await;
    db.execute_batch("CREATE TRIGGER reject_host BEFORE INSERT ON timeline_events WHEN NEW.kind='host-config/updated' BEGIN SELECT RAISE(ABORT,'write failure'); END;").unwrap();
    let failed = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"tools":["read"]}),
        )
        .await;
    assert!(failed.get("error").is_some(), "{failed}");
    assert_eq!(db.query_row("SELECT count(*) FROM timeline_events WHERE session_id=?1 AND kind='host-config/updated'",[&id],|row|row.get::<_,i64>(0)).unwrap(),1);
    server.shutdown();
    let _ = server.join().await;
    assert!(dim_agent_capabilities::host_config::get(&session).is_err());
}

fn legacy_fingerprint(
    stored: &str,
    base: Option<&str>,
    append: Option<&str>,
    missing: bool,
) -> String {
    use sha2::{Digest, Sha256};
    let digest = |s: &str| format!("{:x}", Sha256::digest(s.as_bytes()));
    let mut record: Value = serde_json::from_str(stored).unwrap();
    record["system_prompt_sha256"] = json!(base.map(digest));
    if missing {
        record
            .as_object_mut()
            .unwrap()
            .remove("append_system_prompt_sha256");
    } else {
        record["append_system_prompt_sha256"] = json!(append.map(digest));
    }
    record.to_string()
}

pub(super) async fn old_creation(
    home: &Path,
    postgres: Option<&Path>,
    id: &str,
    base: Option<&str>,
    append: Option<&str>,
    missing: bool,
) {
    if let Some(path) = postgres {
        let url = std::fs::read_to_string(path).unwrap();
        let (db, connection) = tokio_postgres::connect(url.trim(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        assert_eq!(db.execute(
            "UPDATE timeline_events SET kind='legacy/created' WHERE session_id=$1 AND kind='host-config/created'",
            &[&id],
        ).await.unwrap(),1);
        if let Some(row) = db
            .query_opt(
                "SELECT fingerprint FROM session_launch_keys WHERE session_id=$1",
                &[&id],
            )
            .await
            .unwrap()
        {
            let fingerprint = legacy_fingerprint(row.get(0), base, append, missing);
            assert_eq!(
                db.execute(
                    "UPDATE session_launch_keys SET fingerprint=$2 WHERE session_id=$1",
                    &[&id, &fingerprint]
                )
                .await
                .unwrap(),
                1
            );
        }
    } else {
        use rusqlite::OptionalExtension;
        let db = rusqlite::Connection::open(home.join("native/dimcode.sqlite")).unwrap();
        assert_eq!(db.execute(
            "UPDATE timeline_events SET kind='legacy/created', body=replace(body,'host-config','legacy') WHERE session_id=?1 AND kind='host-config/created'",
            [id],
        ).unwrap(),1);
        if let Some(stored) = db
            .query_row(
                "SELECT fingerprint FROM session_launch_keys WHERE session_id=?1",
                [id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .unwrap()
        {
            let fingerprint = legacy_fingerprint(&stored, base, append, missing);
            assert_eq!(
                db.execute(
                    "UPDATE session_launch_keys SET fingerprint=?2 WHERE session_id=?1",
                    [id, &fingerprint]
                )
                .unwrap(),
                1
            );
        }
    }
}

async fn reject_unverified_prompt(
    client: &mut Client,
    model: &Recorder,
    id: &str,
    system: &str,
    candidates: &[&str],
) {
    let params = json!({"sessionId":id});
    let initial = client.rpc(GET, params.clone()).await;
    assert_eq!(initial["result"], json!({"version":0,"tools":["glob"]}));
    let turn = async |client: &mut Client, text: &str| {
        let count = model.requests.lock().unwrap().len();
        deletion::turn(client, id, text).await;
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), count + 1);
        requests[count].clone()
    };
    let original = turn(client, "before the rejected change").await;
    assert!(matches!(
        original.system.as_deref(),
        Some(dim_agent_types::SystemPrompt::Text(text)) if text.contains(system)
    ));
    for previous in candidates {
        for replacement in ["NEW_HOST", ""] {
            let result = client
                .rpc(
                    UPDATE,
                    json!({
                        "sessionId":id,"expectedVersion":0,"tools":["read"],
                        "previousAppendSystemPrompt":previous,"appendSystemPrompt":replacement
                    }),
                )
                .await;
            assert_eq!(
                result["error"]["code"], -32602,
                "previous={previous:?}, replacement={replacement:?}, {result}"
            );
            assert_eq!(
                client.rpc(GET, params.clone()).await["result"],
                initial["result"]
            );
            let request = turn(client, "after the rejected change").await;
            assert_eq!(request.system, original.system);
            assert_eq!(request.tools, original.tools);
        }
    }
    let tools = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"tools":["read"]}),
        )
        .await;
    assert_ok(&tools);
    assert!(tools["result"]["version"].as_u64().unwrap() > 0);
    assert_eq!(tools["result"]["tools"], json!(["read"]));
    assert!(tools["result"].get("appendSystemPrompt").is_none());
    let rejected = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":tools["result"]["version"],
                "previousAppendSystemPrompt":candidates.last().unwrap(),"appendSystemPrompt":""
            }),
        )
        .await;
    assert_eq!(rejected["error"]["code"], -32602);
    assert_eq!(client.rpc(GET, params).await["result"], tools["result"]);
    let request = turn(client, "after changing only tools").await;
    assert_eq!(request.system, original.system);
    assert_eq!(request.tools.as_ref().unwrap()[0].name, "read");
}

async fn legacy_sessions(postgres: Option<PathBuf>) {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), postgres.clone()).await;
    let _ = create_host(&mut client, home.path()).await;
    let long = std::iter::repeat_n("123456789012345678901234567890", 8192)
        .collect::<Vec<_>>()
        .join("\n\n");
    let original = "first\n\nOLD_HOST";
    let cases = [
        ("BASE_HOST", Some(original), false, false),
        ("BASE_HOST", Some(original), true, false),
        ("BASE_HOST", Some(original), true, true),
        ("BASE_HOST", None, true, false),
        ("BASE_HOST\n\nBASE_TAIL", None, false, false),
        ("", None, false, false),
        ("", Some(original), true, false),
        (&long, Some("end"), true, false),
    ];
    let mut sessions = Vec::new();
    for (base, append, keyed, _) in cases {
        let system = match append {
            None => base.to_owned(),
            Some(text) if base.is_empty() => text.to_owned(),
            Some(text) => format!("{base}\n\n{text}"),
        };
        let mut params =
            json!({"cwd":home.path().join("work"),"tools":["glob"],"systemPrompt":system});
        if keyed {
            params["launchId"] = json!(uuid::Uuid::new_v4().to_string());
        }
        let reply = client.rpc("session.create", params).await;
        assert_ok(&reply);
        let id = reply["result"]["sessionId"].as_str().unwrap().to_owned();
        let session = server.agent().unwrap().get_session(&id).unwrap();
        let snapshot = session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap();
        assert!(
            !snapshot
                .entries
                .keys()
                .any(|(source, _)| source == "dim/host-append")
        );
        if !system.is_empty() {
            assert!(
                snapshot
                    .entries
                    .values()
                    .any(|entry| entry.source == "dim/session" && entry.body == system)
            );
        }
        sessions.push((id, system));
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    for ((id, _), (base, append, _, missing)) in sessions.iter().zip(cases) {
        old_creation(
            home.path(),
            postgres.as_deref(),
            id,
            Some(base),
            append,
            missing,
        )
        .await;
    }
    let (server, mut client, model) = product(home.path(), postgres.clone()).await;
    for ((id, system), (base, append, keyed, missing)) in sessions.iter().zip(cases) {
        let mut patch = json!({"sessionId":id,"expectedVersion":0,"tools":["read"],
            "appendSystemPrompt":"NEW_HOST"});
        if !keyed || missing {
            assert_eq!(
                client.rpc(UPDATE, patch.clone()).await["error"]["code"],
                -32602
            );
            patch["previousAppendSystemPrompt"] = json!("bad");
            assert_eq!(client.rpc(UPDATE, patch).await["error"]["code"], -32602);
            let candidates: &[&str] = match append {
                Some(text) => &["OLD_HOST", text],
                None if base.is_empty() => &[""],
                None => &["BASE_TAIL"],
            };
            reject_unverified_prompt(&mut client, &model, id, system, candidates).await;
            continue;
        }
        let initial = client.rpc(GET, json!({"sessionId":id})).await;
        assert_ok(&initial);
        assert_eq!(
            initial["result"]["appendSystemPrompt"],
            append.unwrap_or_default()
        );
        let change = client.rpc(UPDATE, patch).await;
        assert_ok(&change);
        if base == long {
            continue;
        }
        deletion::turn(&mut client, id, "check migration").await;
        let request = model.requests.lock().unwrap().last().unwrap().clone();
        let prompt = serde_json::to_string(&request.system).unwrap();
        assert!(
            prompt.contains(base) && prompt.contains("NEW_HOST") && !prompt.contains("OLD_HOST")
        );
        assert_eq!(request.tools.as_ref().unwrap()[0].name, "read");
    }
    let id = &sessions[1].0;
    let state = client.rpc(GET, json!({"sessionId":id})).await;
    let clear = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,
        "expectedVersion":state["result"]["version"],"appendSystemPrompt":""}),
        )
        .await;
    assert_ok(&clear);
    deletion::turn(&mut client, id, "migrate and clear").await;
    assert_request(
        model.requests.lock().unwrap().last().unwrap(),
        id,
        &["read"],
        "BASE_HOST",
        "OLD_HOST",
    );
    let profile=client.rpc("agent.create",json!({
        "profile":{"name":"matching","description":"","systemPrompt":"BASE_HOST\n\nfirst\n\nOLD_HOST","tools":[]}
    })).await;
    assert_ok(&profile);
    assert_ok(
        &client
            .rpc(
                "session.agent.update",
                json!({
                    "sessionId":id,"branchId":"main","agentId":profile["result"]["agentId"]
                }),
            )
            .await,
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(home.path(), postgres).await;
    let tools = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":clear["result"]["version"],"tools":["glob"]
            }),
        )
        .await;
    assert_ok(&tools);
    deletion::turn(&mut client, id, "preserve profile").await;
    assert_request(
        model.requests.lock().unwrap().last().unwrap(),
        id,
        &["glob"],
        "OLD_HOST",
        "NEW_HOST",
    );
    let session = server.agent().unwrap().get_session(id).unwrap();
    let snapshot = session
        .line("main")
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    assert!(snapshot.entries.values().any(
        |entry| entry.source == "dim/session" && entry.body == "BASE_HOST\n\nfirst\n\nOLD_HOST"
    ));
    assert!(
        !snapshot
            .entries
            .keys()
            .any(|(source, _)| source == "dim/host-append")
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_migrates_combined_legacy_prompts_only_once() {
    legacy_sessions(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_migrates_combined_legacy_prompts_only_once() {
    legacy_sessions(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

async fn profile_launch_keys(postgres: Option<PathBuf>) {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), postgres.clone()).await;
    let _ = create_host(&mut client, home.path()).await;
    let short = "AA\n\nBB";
    let long = "AA\n\nBB\n\nCC\n\nDD\n\nEE";
    let mut cases = Vec::new();
    for append in [short, long] {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd":home.path().join("work"),"launchId":uuid::Uuid::new_v4().to_string(),
                    "tools":["glob"],"systemPrompt":format!("BASE_HOST\n\n{append}")
                }),
            )
            .await;
        assert_ok(&created);
        cases.push((
            created["result"]["sessionId"].as_str().unwrap().to_owned(),
            append,
        ));
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    for (id, append) in &cases {
        old_creation(
            home.path(),
            postgres.as_deref(),
            id,
            None,
            Some(append),
            false,
        )
        .await;
    }
    let (server, mut client, model) = product(home.path(), postgres.clone()).await;
    for (id, append) in &cases {
        let params = json!({"sessionId":id});
        let initial = client.rpc(GET, params.clone()).await;
        assert_ok(&initial);
        let mut patch = json!({
            "sessionId":id,"expectedVersion":0,"tools":["read"],"appendSystemPrompt":"NEW_HOST"
        });
        if *append == short {
            assert_eq!(initial["result"]["appendSystemPrompt"], short);
        } else {
            assert_eq!(initial["result"], json!({"version":0,"tools":["glob"]}));
            assert_eq!(
                client.rpc(UPDATE, patch.clone()).await["error"]["code"],
                -32602
            );
            assert_eq!(
                client.rpc(GET, params.clone()).await["result"],
                initial["result"]
            );
            let tools = client
                .rpc(
                    UPDATE,
                    json!({
                        "sessionId":id,"expectedVersion":0,"tools":["read"]
                    }),
                )
                .await;
            assert_ok(&tools);
            assert_eq!(tools["result"]["tools"], json!(["read"]));
            assert!(tools["result"].get("appendSystemPrompt").is_none());
            assert!(tools["result"]["version"].as_u64().unwrap() > 0);
            deletion::turn(&mut client, id, "keep the unverified text").await;
            assert_request(
                model.requests.lock().unwrap().last().unwrap(),
                id,
                &["read"],
                "EE",
                "NEW_HOST",
            );
            patch["expectedVersion"] = tools["result"]["version"].clone();
            patch["previousAppendSystemPrompt"] = json!("EE");
            assert_eq!(
                client.rpc(UPDATE, patch.clone()).await["error"]["code"],
                -32602
            );
            assert_eq!(client.rpc(GET, params).await["result"], tools["result"]);
            patch["previousAppendSystemPrompt"] = json!(append);
        }
        let changed = client.rpc(UPDATE, patch).await;
        assert_ok(&changed);
        assert_eq!(changed["result"]["appendSystemPrompt"], "NEW_HOST");
        deletion::turn(&mut client, id, "migrate").await;
        assert_request(
            model.requests.lock().unwrap().last().unwrap(),
            id,
            &["read"],
            "NEW_HOST",
            "AA",
        );
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(home.path(), postgres).await;
    for (id, _) in cases {
        let restored = client.rpc(GET, json!({"sessionId":id})).await;
        assert_eq!(restored["result"]["appendSystemPrompt"], "NEW_HOST");
        deletion::turn(&mut client, &id, "verify migration").await;
        assert_request(
            model.requests.lock().unwrap().last().unwrap(),
            &id,
            &["read"],
            "NEW_HOST",
            "AA",
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_verifies_an_append_digest_without_a_base_digest() {
    profile_launch_keys(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_verifies_an_append_digest_without_a_base_digest() {
    profile_launch_keys(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review2_zero_cut_child_keeps_the_adopted_host_append() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let id = create_host_with(&mut client, home.path(), &["branch"]).await;
    let open = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"early"}),
        )
        .await;
    assert_ok(&open);
    let child = open["result"]["branch"]["branchId"].as_str().unwrap();
    let line = json!({"sessionId":id,"branchId":child});
    assert_ok(&client.rpc("session.idle", line.clone()).await);
    assert_ok(&client.rpc("session.branch_set_default", line.clone()).await);
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":0,"appendSystemPrompt":"NEW_HOST"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":child,"text":"use new host prompt"}),
            )
            .await,
    );
    let idle = client.rpc("session.idle", line).await;
    assert_ok(&idle);
    let last_system = |model: &Recorder| {
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().system).unwrap()
    };
    let on_child = last_system(&model);
    assert!(
        on_child.contains("NEW_HOST") && !on_child.contains("OLD_HOST"),
        "{on_child}"
    );
    let reply = client
        .rpc(
            "session.fork",
            json!({"sessionId":id,"branchId":child,"at":idle["result"]["sequence"]}),
        )
        .await;
    assert_ok(&reply);
    let fid = reply["result"]["sessionId"].as_str().unwrap();
    let read = client.rpc(GET, json!({"sessionId":fid})).await;
    assert_eq!(read["result"]["appendSystemPrompt"], "NEW_HOST", "{read}");
    let fork = server.agent().unwrap().get_session(fid).unwrap();
    let events = chain_events(&fork, "main", ..).await.unwrap();
    let update = events
        .iter()
        .find(|event| event.kind.key() == "host-config/updated")
        .expect("the adopted update survived the zero root cut");
    assert_eq!(read["result"]["version"], update.sequence);
    assert!(events.iter().any(|event| {
        matches!(&event.kind, EventKind::Extension(ext)
            if ext.key() == "host-config/adopted" && ext.data()["version"] == update.sequence)
    }));
    deletion::turn(&mut client, fid, "after copy").await;
    let after_copy = last_system(&model);
    let early = client
        .rpc("session.fork", json!({"sessionId":fid,"at":0}))
        .await;
    assert_ok(&early);
    let early_id = early["result"]["sessionId"].as_str().unwrap();
    let early_read = client.rpc(GET, json!({"sessionId":early_id})).await;
    assert_eq!(
        early_read["result"]["appendSystemPrompt"], "OLD_HOST",
        "{early_read}"
    );
    let early_fork = server.agent().unwrap().get_session(early_id).unwrap();
    assert!(
        chain_events(&early_fork, "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|event| event.kind.key() == "host-config/created"),
        "a cut before the copied creation keeps its boundary"
    );
    let head = fork.sequence("main").unwrap();
    let late = client
        .rpc("session.fork", json!({"sessionId":fid,"at":head}))
        .await;
    assert_ok(&late);
    let late_read = client
        .rpc(
            GET,
            json!({"sessionId":late["result"]["sessionId"].as_str().unwrap()}),
        )
        .await;
    assert_eq!(
        late_read["result"]["appendSystemPrompt"], "NEW_HOST",
        "{late_read}"
    );
    drop(fork);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(home.path(), None).await;
    let restored = client.rpc(GET, json!({"sessionId":fid})).await;
    assert_eq!(
        restored["result"]["appendSystemPrompt"], "NEW_HOST",
        "{restored}"
    );
    deletion::turn(&mut client, fid, "after restart").await;
    let after_restart = last_system(&model);
    server.shutdown();
    server.join().await.unwrap();
    for system in [after_copy, after_restart] {
        assert!(
            system.contains("NEW_HOST") && !system.contains("OLD_HOST"),
            "{system}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review2_zero_cut_child_without_an_update_keeps_its_creation_boundary() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let id = create_host_with(&mut client, home.path(), &["branch"]).await;
    let open = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"early"}),
        )
        .await;
    assert_ok(&open);
    let child = open["result"]["branch"]["branchId"].as_str().unwrap();
    let line = json!({"sessionId":id,"branchId":child});
    assert_ok(&client.rpc("session.idle", line.clone()).await);
    assert_ok(&client.rpc("session.branch_set_default", line.clone()).await);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":child,"text":"use host prompt"}),
            )
            .await,
    );
    let idle = client.rpc("session.idle", line).await;
    assert_ok(&idle);
    let reply = client
        .rpc(
            "session.fork",
            json!({"sessionId":id,"branchId":child,"at":idle["result"]["sequence"]}),
        )
        .await;
    assert_ok(&reply);
    let fid = reply["result"]["sessionId"].as_str().unwrap();
    let read = client.rpc(GET, json!({"sessionId":fid})).await;
    assert_eq!(read["result"]["appendSystemPrompt"], "OLD_HOST", "{read}");
    let fork = server.agent().unwrap().get_session(fid).unwrap();
    assert!(
        chain_events(&fork, "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|event| event.kind.key() == "host-config/created"),
        "the copy holds the creation boundary"
    );
    deletion::turn(&mut client, fid, "after copy").await;
    let system =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().system).unwrap();
    server.shutdown();
    server.join().await.unwrap();
    assert!(system.contains("OLD_HOST"), "{system}");
}

async fn fork_instructions(postgres: Option<PathBuf>) {
    let home = private_temp_dir("dh-");
    let home = home.path();
    let (server, mut client, _) = product(home, postgres.clone()).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.fork.appendSystemPrompt"))
    );
    let source = create_host_with(&mut client, home, &["branch"]).await;
    deletion::turn(&mut client, &source, "first").await;
    let session = server.agent().unwrap().get_session(&source).unwrap();
    let at = session.sequence("main").unwrap();
    let opened = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId":source,"parentBranchId":"main","at":at,"prompt":"alternative"
            }),
        )
        .await;
    assert_ok(&opened);
    let branch = opened["result"]["branch"]["branchId"].as_str().unwrap();
    let line = json!({"sessionId":source,"branchId":branch});
    let idle = client.rpc("session.idle", line.clone()).await;
    assert_ok(&idle);
    assert_ok(&client.rpc("session.branch_set_default", line).await);
    let update = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":source,"expectedVersion":0,"appendSystemPrompt":"LATER_HOST"
            }),
        )
        .await;
    assert_ok(&update);
    let mut expected = vec![(source.clone(), update["result"].clone())];
    for cut in [
        json!({"sessionId":source,"at":0}),
        json!({"sessionId":source,"at":at}),
        json!({"sessionId":source,"branchId":branch,"at":idle["result"]["sequence"]}),
    ] {
        for prompt in [None, Some("OLD_HOST"), Some("COPY_HOST")] {
            let mut params = cut.clone();
            if let Some(text) = prompt {
                params["appendSystemPrompt"] = json!(text);
            }
            let forked = client.rpc("session.fork", params).await;
            assert_ok(&forked);
            let id = forked["result"]["sessionId"].as_str().unwrap();
            let read = client.rpc(GET, json!({"sessionId":id})).await;
            assert_ok(&read);
            let config = &read["result"];
            assert_eq!(config["appendSystemPrompt"], prompt.unwrap_or("OLD_HOST"));
            assert_eq!(config["tools"], json!(["branch"]));
            let fork = server.agent().unwrap().get_session(id).unwrap();
            let events = chain_events(&fork, "main", ..).await.unwrap();
            let writes = events
                .iter()
                .filter(|e| e.kind.key() == "host-config/updated")
                .count();
            assert_eq!(writes, usize::from(prompt == Some("COPY_HOST")));
            assert_eq!(config["version"] == 0, writes == 0);
            expected.push((id.to_owned(), config.clone()));
        }
    }
    let read = client.rpc(GET, json!({"sessionId":source})).await;
    assert_eq!(read["result"], update["result"]);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, _) = product(home, postgres).await;
    for (id, config) in expected {
        let read = client.rpc(GET, json!({"sessionId":id})).await;
        assert_eq!(read["result"], config, "{read}");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_fork_instructions_follow_the_selected_cut_after_restart() {
    fork_instructions(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_fork_instructions_follow_the_selected_cut_after_restart() {
    fork_instructions(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

async fn failed_fork_instructions(postgres: Option<PathBuf>) {
    let home = private_temp_dir("dh-");
    let home = home.path();
    let (server, mut client, _) = product(home, postgres.clone()).await;
    let source = create_host(&mut client, home).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":home.join("work"),"systemPrompt":"BASE_HOST","appendSystemPrompt":"OLD_HOST",
                "launchId":uuid::Uuid::new_v4().to_string()
            }),
        )
        .await;
    assert_ok(&created);
    let legacy = created["result"]["sessionId"].as_str().unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    old_creation(
        home,
        postgres.as_deref(),
        legacy,
        Some("BASE_HOST"),
        Some("OLD_HOST"),
        false,
    )
    .await;
    let (server, mut client, _) = product(home, postgres.clone()).await;
    let mut observer = Client::new_version(&server, false, 3).await;
    assert_ok(&observer.rpc("session.attention.watch", json!({})).await);
    let pg = if let Some(path) = &postgres {
        let url = std::fs::read_to_string(path).unwrap();
        let (db, conn) = tokio_postgres::connect(url.trim(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(conn);
        Some(db)
    } else {
        None
    };
    let count = async || -> i64 {
        let sql = "SELECT COUNT(*) FROM agent_sessions";
        match &pg {
            Some(db) => db.query_one(sql, &[]).await.unwrap().get(0),
            None => rusqlite::Connection::open(home.join("native/dimcode.sqlite"))
                .unwrap()
                .query_row(sql, [], |row| row.get(0))
                .unwrap(),
        }
    };
    let initial = count().await;
    for id in [legacy, source.as_str()] {
        let read = client.rpc(GET, json!({"sessionId":id})).await;
        assert_eq!(read["result"]["appendSystemPrompt"], "OLD_HOST", "{read}");
        if id == source {
            if let Some(db) = &pg {
                db.batch_execute(
                    "CREATE FUNCTION reject_update() RETURNS trigger AS $$
                    BEGIN RAISE EXCEPTION 'write failed'; END; $$ LANGUAGE plpgsql;
                    CREATE TRIGGER reject_update BEFORE INSERT ON timeline_events
                    FOR EACH ROW WHEN (NEW.kind='host-config/updated')
                    EXECUTE FUNCTION reject_update();",
                )
                .await
                .unwrap();
            } else {
                rusqlite::Connection::open(home.join("native/dimcode.sqlite"))
                    .unwrap()
                    .execute_batch(
                        "CREATE TRIGGER reject_update BEFORE INSERT ON timeline_events
                    WHEN NEW.kind='host-config/updated' BEGIN SELECT RAISE(ABORT,'failed'); END;",
                    )
                    .unwrap();
            }
        }
        for text in [Value::Null, json!(123), json!("COPY_HOST")] {
            let reply = client
                .rpc(
                    "session.fork",
                    json!({
                        "sessionId":id,"at":0,"appendSystemPrompt":text,"cwd":home.join("user")
                    }),
                )
                .await;
            assert_eq!(reply["error"]["code"], -32602, "{reply}");
            assert_eq!(count().await, initial);
            let listed = observer
                .rpc("session.summaries", json!({"includeClosed":true}))
                .await;
            assert_eq!(listed["result"].as_array().unwrap().len() as i64, initial);
            assert!(observer.notices.is_empty(), "{:?}", observer.notices);
            assert_eq!(
                client.rpc(GET, json!({"sessionId":id})).await["result"],
                read["result"]
            );
        }
    }
    if let Some(db) = &pg {
        db.batch_execute(
            "CREATE TRIGGER reject_cleanup BEFORE DELETE ON agent_sessions
             FOR EACH ROW EXECUTE FUNCTION reject_update();",
        )
        .await
        .unwrap();
    } else {
        rusqlite::Connection::open(home.join("native/dimcode.sqlite"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_cleanup BEFORE DELETE ON agent_sessions
                 BEGIN SELECT RAISE(ABORT,'cleanup failed'); END;",
            )
            .unwrap();
    }
    let reply = client
        .rpc(
            "session.fork",
            json!({"sessionId":source,"at":0,"appendSystemPrompt":"COPY_HOST"}),
        )
        .await;
    assert!(reply.get("error").is_some(), "{reply}");
    assert_eq!(count().await, initial + 1);
    let sql = "SELECT session_id FROM agent_sessions WHERE session_id NOT IN ($1,$2)";
    let copy: String = match &pg {
        Some(db) => db.query_one(sql, &[&source, &legacy]).await.unwrap().get(0),
        None => rusqlite::Connection::open(home.join("native/dimcode.sqlite"))
            .unwrap()
            .query_row(sql, [&source, legacy], |row| row.get(0))
            .unwrap(),
    };
    async fn visibility(client: &mut Client, id: &str) -> (usize, usize, u64) {
        let summaries = client
            .rpc("session.summaries", json!({"includeClosed":true}))
            .await;
        let catalog = client
            .rpc("session.catalog", json!({"limit":10,"includeClosed":true}))
            .await;
        let workspaces = client.rpc("session.workspace.summaries", json!({})).await;
        let export = client.rpc("session.export", json!({"sessionId":id})).await;
        assert_eq!(
            export["error"]["data"]["appError"], "session_closed",
            "{export}"
        );
        let attach = client.rpc("session.attach", json!({"sessionId":id})).await;
        let read = client.rpc(GET, json!({"sessionId":id})).await;
        assert!(attach.get("error").is_some(), "{attach}");
        assert!(read.get("error").is_some(), "{read}");
        (
            summaries["result"].as_array().unwrap().len(),
            catalog["result"]["sessions"].as_array().unwrap().len(),
            workspaces["result"]["workspaces"][0]["sessionCount"]
                .as_u64()
                .unwrap(),
        )
    }
    if let Some(db) = &pg {
        db.batch_execute(
            "DROP TRIGGER reject_cleanup ON agent_sessions;
             DROP TRIGGER reject_update ON timeline_events;
             DROP FUNCTION reject_update();",
        )
        .await
        .unwrap();
    } else {
        rusqlite::Connection::open(home.join("native/dimcode.sqlite"))
            .unwrap()
            .execute_batch("DROP TRIGGER reject_cleanup; DROP TRIGGER reject_update;")
            .unwrap();
    }
    let before = visibility(&mut observer, &copy).await;
    drop((client, observer));
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, _) = product(home, postgres).await;
    let after = visibility(&mut client, &copy).await;
    assert!(server.agent().unwrap().get_session(&source).is_none());
    let exported = client
        .rpc("session.export", json!({"sessionId":source}))
        .await;
    assert_ok(&exported);
    assert_eq!(exported["result"]["archive"]["sourceSessionId"], source);
    assert!(server.agent().unwrap().get_session(&source).is_none());
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!([before, after], [(2, 2, 2); 2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_failed_fork_instructions_never_publish_a_copy() {
    failed_fork_instructions(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_failed_fork_instructions_never_publish_a_copy() {
    failed_fork_instructions(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_use_after_reload_adopts_the_current_host_prompt() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let id = create_host_with(&mut client, home.path(), &["branch"]).await;
    let mut branches = Vec::new();
    for name in ["early", "sibling"] {
        let opened = client
            .rpc(
                "session.branch_create",
                json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":name}),
            )
            .await;
        assert_ok(&opened);
        let child = opened["result"]["branch"]["branchId"].as_str().unwrap();
        let line = json!({"sessionId":id,"branchId":child});
        assert_ok(&client.rpc("session.idle", line).await);
        branches.push(child.to_owned());
    }
    let child = branches[0].as_str();
    let sibling = branches[1].as_str();
    let line = json!({"sessionId":id,"branchId":child});
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, model) = product(home.path(), None).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let loaded = server.agent().unwrap().get_session(&id).unwrap();
    assert!(matches!(
        loaded.line(child),
        Err(dim_agent_runtime::AgentError::Reloading(_))
    ));
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":0,"appendSystemPrompt":"NEW_HOST"}),
            )
            .await,
    );
    assert!(matches!(
        loaded.line(child),
        Err(dim_agent_runtime::AgentError::Reloading(_))
    ));
    let skills = client.rpc("session.skills", line.clone()).await;
    assert_ok(&skills);
    assert!(skills["result"]["skills"].is_array());
    assert!(loaded.line(child).is_ok());
    let profile = client
        .rpc(
            "agent.create",
            json!({"profile":{
                "name":"child", "description":"", "systemPrompt":"CHILD_PROFILE", "tools":[]
            }}),
        )
        .await;
    assert_ok(&profile);
    assert!(matches!(
        loaded.line(sibling),
        Err(dim_agent_runtime::AgentError::Reloading(_))
    ));
    let changed = client
        .rpc(
            "session.agent.update",
            json!({"sessionId":id,"branchId":sibling,"agentId":profile["result"]["agentId"]}),
        )
        .await;
    assert_ok(&changed);
    assert!(loaded.line(sibling).is_ok());
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":child,"text":"resume"}),
            )
            .await,
    );
    assert_ok(&client.rpc("session.idle", line).await);
    let system =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().system).unwrap();
    assert!(
        system.contains("NEW_HOST") && !system.contains("OLD_HOST"),
        "{system}"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
