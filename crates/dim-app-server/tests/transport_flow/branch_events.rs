use super::*;
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_runtime::BranchOptions;
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::testing::branch_events;
use dim_agent_types::{BranchCreateAt, BranchSource, EventKind, InputMode};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_transports_encode_the_v1_branch_create_boundary_live() {
    for (ws, advance) in [(false, false), (true, false), (false, true), (true, true)] {
        let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
        let mut live = Client::new(&server, ws).await;
        let created = live.rpc("session.create", create(json!(["echo"]))).await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = agent.get_session(id).unwrap();
        session
            .submit("parent".into(), InputMode::Queue, "main")
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        session.stop("main", "control cursor".into()).await.unwrap();
        let initial = live.rpc("session.attach", json!({"sessionId":id})).await;
        assert_eq!(initial["result"]["sessionId"], id);
        let live_after = session.sequence("main").unwrap();
        session.idle("main").await.unwrap();
        let high = session.sequence("main").unwrap();
        if advance {
            session
                .interrupt("main", "after the fixed cut".into())
                .unwrap();
        }
        let child = session
            .branch(
                "main".into(),
                high,
                BranchOptions {
                    prompt: "child".into(),
                    source: BranchSource::Tool {
                        turn_id: "turn".into(),
                        request_id: "request".into(),
                        call_id: "call".into(),
                    },
                    title: None,
                },
            )
            .await
            .unwrap();
        session.idle(&child).await.unwrap();
        let events = branch_events(&session, "main", ..).await.unwrap();
        let create = events
            .iter()
            .find(|event| matches!(&event.kind, EventKind::BranchCreate(data) if data.branch == child))
            .unwrap();
        assert!(
            matches!(&create.kind, EventKind::BranchCreate(data) if data.branch == child
                && ((!advance && data.at == BranchCreateAt::Create {}) || data.at == BranchCreateAt::Sequence { sequence: high })),
            "a fixed cut either names the current tail or retains its sequence when later facts advance it: {create:?}"
        );
        let through_create: Vec<_> = events
            .iter()
            .filter(|event| event.sequence <= create.sequence)
            .cloned()
            .collect();
        let notices = receive_events_through(&mut live, live_after, create.sequence).await;
        assert_eq!(notices, v1_events(&through_create, live_after));
        let boundary = notices
            .iter()
            .find(|notice| notice["sequence"] == create.sequence)
            .expect("the live stream includes the branch creation");
        assert!(boundary["data"].get("at").is_none());
        let local = branch_events(&session, &child, ..).await.unwrap();
        assert!(
            matches!(&local[0].kind, EventKind::BranchStart(data) if data.create_event == Some(create.sequence))
        );
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restored_task_branches_are_discovered_locally_and_named_stops_preserve_the_leader() {
    async fn page(client: &mut Client, session: &str, branch: &str) -> Value {
        let reply = client
            .rpc(
                "session.history",
                json!({"sessionId":session,
            "branchId":branch,"after":0,"limit":256}),
            )
            .await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["done"], true);
        reply["result"].clone()
    }

    let store = super::deletion::Store::new();
    let work = store.0.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let (server, _) = super::fork::launch_configured(&store, &work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":work,"tools":["exec","branch"],
        "permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":session}))
            .await,
    );
    let mut branches = Vec::new();
    let mut receipts = Vec::new();
    let mut parent = "main".to_owned();
    for label in ["child", "nested"] {
        let parent_page = page(&mut client, &session, &parent).await;
        let prompt = format!(
            "tool:exec {}",
            json!({"command":format!("printf {label}"),
            "runInBackground":true,"timeoutMs":-1})
        );
        let created = client
            .rpc(
                "session.branch_create",
                json!({"sessionId":session,
            "parentBranchId":parent,"at":parent_page["through"],"prompt":prompt}),
            )
            .await;
        assert_ok(&created);
        let branch = created["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned();
        let task = loop {
            let notice = client.notice("session.event").await;
            let params = &notice["params"];
            if params["sessionId"] == session
                && params["branchId"] == branch
                && params["event"]["type"] == "exec"
                && params["event"]["name"] == "ended"
                && params["event"]["data"]["status"] == "completed"
            {
                break params["event"]["data"]["task_id"].clone();
            }
        };
        let history = page(&mut client, &session, &branch).await;
        let events = history["events"].as_array().unwrap();
        assert!(
            events.iter().any(|event| event["type"] == "exec"
                && event["name"] == "started"
                && event["data"]["task_id"] == task),
            "the history carries the started fact of the ended command"
        );
        receipts.push(task);
        assert_ok(
            &client
                .rpc(
                    "session.idle",
                    json!({"sessionId":session,"branchId":branch}),
                )
                .await,
        );
        parent = branch.clone();
        branches.push(branch);
    }
    let main = page(&mut client, &session, "main").await;
    assert!(
        !main["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "input"
                && event["name"] == "message"
                && event["data"].get("user").is_some()),
        "main has no user conversation: {main}"
    );
    let socket = server.unix_path.clone().unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(socket.parent().unwrap());

    let (server, _) = super::fork::launch_configured(&store, &work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":session}))
            .await,
    );
    let mut discovered = std::collections::HashSet::new();
    while discovered.len() != 3 {
        let state = client.notice("session.state").await;
        assert_eq!(state["params"]["sessionId"], session);
        discovered.insert(state["params"]["branchId"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        discovered,
        ["main".to_owned(), branches[0].clone(), branches[1].clone()]
            .into_iter()
            .collect()
    );
    for (index, branch) in branches.iter().enumerate() {
        let history = page(&mut client, &session, branch).await;
        let commands: Vec<_> = history["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["type"] == "exec" && event["name"] == "started")
            .map(|event| event["data"]["task_id"].clone())
            .collect();
        assert_eq!(
            commands,
            [receipts[index].clone()],
            "local history excludes ancestor commands"
        );
        assert!(
            history["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["type"] == "exec"
                    && event["name"] == "ended"
                    && event["data"]["task_id"] == receipts[index]
                    && event["data"]["status"] == "completed")
        );
    }
    let stopped = client
        .rpc(
            "session.exec.stop",
            json!({"sessionId":session,"branchId":branches[0],"taskId":receipts[0]}),
        )
        .await;
    assert_eq!(stopped["result"]["status"], "completed", "{stopped}");
    let output = client
        .rpc(
            "session.exec.output.page",
            json!({"sessionId":session,"branchId":branches[1],"taskId":receipts[1]}),
        )
        .await;
    assert_eq!(output["result"]["text"], "nested", "{output}");
    let mut active = Vec::new();
    for branch in &branches {
        let prompt = format!(
            "tool:exec {}",
            json!({"command":"printf running; sleep 60",
            "runInBackground":true,"timeoutMs":-1})
        );
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":session,"branchId":branch,"text":prompt}),
                )
                .await,
        );
        let task = loop {
            let notice = client.notice("session.event").await;
            let params = &notice["params"];
            if params["branchId"] == *branch
                && params["event"]["type"] == "exec"
                && params["event"]["name"] == "started"
                && !receipts.contains(&params["event"]["data"]["task_id"])
            {
                break params["event"]["data"]["task_id"].clone();
            }
        };
        active.push(task);
    }
    for (index, branch) in branches.iter().enumerate() {
        let stopped = client
            .rpc(
                "session.exec.stop",
                json!({"sessionId":session,
            "branchId":branch,"taskId":active[index]}),
            )
            .await;
        assert_ok(&stopped);
        assert_eq!(stopped["result"]["task_id"], active[index]);
        assert_eq!(stopped["result"]["status"], "cancelled");
        let history = page(&mut client, &session, branch).await;
        assert!(
            history["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["type"] == "exec"
                    && event["name"] == "ended"
                    && event["data"]["task_id"] == active[index]
                    && event["data"]["status"] == "cancelled")
        );
        if index == 0 {
            let untouched = page(&mut client, &session, &branches[1]).await;
            assert!(
                !untouched["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| event["type"] == "exec"
                        && event["name"] == "ended"
                        && event["data"]["task_id"] == active[1])
            );
        }
    }
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":"main",
        "text":"leader remains usable after named child stops"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session,"branchId":"main"}),
            )
            .await,
    );
    let main = page(&mut client, &session, "main").await;
    assert!(
        main["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "input"
                && event["name"] == "message"
                && event["data"]["user"]["content"][0]["text"]
                    == "leader remains usable after named child stops")
    );
    assert!(
        !main["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "exec")
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_exec_stop_supports_batch_all_and_single_task_default_branch() {
    async fn page(client: &mut Client, session: &str, branch: &str) -> Value {
        let reply = client
            .rpc(
                "session.history",
                json!({"sessionId": session, "branchId": branch, "after": 0, "limit": 256}),
            )
            .await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["done"], true);
        reply["result"].clone()
    }

    let store = super::deletion::Store::new();
    let work = store.0.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let (server, _) = super::fork::launch_configured(&store, &work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": work,
                "tools": ["exec", "branch"],
                "permissionPolicy": {
                    "preset": "full-access",
                    "allowedTools": [],
                    "disallowedTools": []
                }
            }),
        )
        .await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": session}))
            .await,
    );

    let invalid = client
        .rpc(
            "session.exec.stop",
            json!({"sessionId": session, "taskId": 42}),
        )
        .await;
    assert_eq!(invalid["error"]["code"], -32602, "{invalid}");
    assert_eq!(
        invalid["error"]["data"],
        json!({
            "appError": "invalid_params",
            "method": "session.exec.stop",
            "field": "taskId",
            "reason": "invalid_type"
        }),
        "{invalid}"
    );

    let spawn_bg = |label: &str| {
        format!(
            "tool:exec {}",
            json!({
                "command": format!("printf {label}; sleep 60"),
                "runInBackground": true,
                "timeoutMs": -1
            })
        )
    };
    let mut seen_tasks = Vec::new();
    async fn wait_exec_started(
        client: &mut Client,
        branch: &str,
        seen: &mut Vec<String>,
    ) -> String {
        loop {
            let notice = client.notice("session.event").await;
            let params = &notice["params"];
            if params["branchId"] == branch
                && params["event"]["type"] == "exec"
                && params["event"]["name"] == "started"
            {
                let id = params["event"]["data"]["task_id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                if !seen.contains(&id) {
                    seen.push(id.clone());
                    return id;
                }
            }
        }
    }

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": session, "branchId": "main", "text": spawn_bg("single")}),
            )
            .await,
    );
    let single_task = wait_exec_started(&mut client, "main", &mut seen_tasks).await;
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": session, "branchId": "main"}),
            )
            .await,
    );
    let single_stopped = client
        .rpc(
            "session.exec.stop",
            json!({"sessionId": session, "taskId": single_task}),
        )
        .await;
    assert_ok(&single_stopped);
    assert_eq!(single_stopped["result"]["task_id"], single_task);
    assert_eq!(single_stopped["result"]["status"], "cancelled");

    let point = page(&mut client, &session, "main").await["through"]
        .as_u64()
        .unwrap();
    let created_branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": session,
                "parentBranchId": "main",
                "at": point,
                "prompt": "child branch for batch stop"
            }),
        )
        .await;
    assert_ok(&created_branch);
    let child = created_branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": session, "branchId": child}),
            )
            .await,
    );

    let mut expected_stopped = Vec::new();
    for (branch, label) in [
        ("main", "batch1"),
        ("main", "batch2"),
        (child.as_str(), "batch3"),
    ] {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId": session, "branchId": branch, "text": spawn_bg(label)}),
                )
                .await,
        );
        let task_id = wait_exec_started(&mut client, branch, &mut seen_tasks).await;
        expected_stopped.push((branch.to_owned(), task_id));
        assert_ok(
            &client
                .rpc(
                    "session.idle",
                    json!({"sessionId": session, "branchId": branch}),
                )
                .await,
        );
    }

    let batch_reply = client
        .rpc(
            "session.exec.stop",
            json!({"sessionId": session, "all": true}),
        )
        .await;
    assert_ok(&batch_reply);
    let mut actual_ids: Vec<String> = batch_reply["result"]["stoppedTaskIds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect();
    actual_ids.sort();
    let mut expected_ids: Vec<String> = expected_stopped
        .iter()
        .map(|(_, task_id)| task_id.clone())
        .collect();
    expected_ids.sort();
    assert_eq!(actual_ids, expected_ids, "{batch_reply}");

    for (branch, task_id) in &expected_stopped {
        let history = page(&mut client, &session, branch).await;
        assert!(
            history["events"].as_array().unwrap().iter().any(|event| {
                event["type"] == "exec"
                    && event["name"] == "ended"
                    && event["data"]["task_id"] == *task_id
                    && event["data"]["status"] == "cancelled"
            }),
            "expected cancelled exec/ended for {task_id} on {branch}"
        );
    }

    let repeat_reply = client
        .rpc(
            "session.exec.stop",
            json!({"sessionId": session, "all": true}),
        )
        .await;
    assert_ok(&repeat_reply);
    assert_eq!(repeat_reply["result"]["stoppedTaskIds"], json!([]));

    server.shutdown();
    server.join().await.unwrap();
}
