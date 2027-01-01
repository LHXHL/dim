use super::*;
use dim_acp::{AcpGateway, Io};
use dim_agent_types::{APPROVAL_TURN_FEATURE, ApprovalSource, EventKind};
use tokio::sync::oneshot;

#[path = "../../fixtures/acp_peer.rs"]
mod peer;
use peer::Peer;

async fn settled<T>(what: &str, fact: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), fact)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn permission(peer: &mut Peer) -> Value {
    let mut request = None;
    while request.is_none() || !peer.updates.iter().any(|u| u["state"] == "requires_action") {
        let frame = peer.read().await;
        if frame["method"] == "session/request_permission" {
            assert!(frame["params"].get("subject").is_none(), "{frame}");
            assert_eq!(frame["params"]["title"], "shell");
            let description = frame["params"]["description"].as_str().unwrap();
            for field in ["Run echo command", "shell", "echo hi", "local"] {
                assert!(description.contains(field), "{frame}");
            }
            assert!(request.replace(frame).is_none());
        } else {
            assert_ne!(
                frame["params"]["update"]["sessionUpdate"], "tool_call_update",
                "{frame}"
            );
            peer.update(frame);
        }
    }
    request.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_turn_permission_has_no_tool_subject() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local_version(&server, &[APPROVAL_TURN_FEATURE], 3).await;
    assert!(
        client
            .features
            .iter()
            .any(|name| name == APPROVAL_TURN_FEATURE)
    );
    let state = MockDriverState::new("mock", MockTurnBehavior::RequestApproval);
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let (_, session) = server
        .service::<dim_app_server::agents::AgentIndex>()
        .unwrap()
        .session(&id)
        .unwrap();
    let resume = json!({"sessionId":id,"cwd":dir.path()});
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    peer.ok("session/resume", resume.clone()).await;
    for action in ["allow", "deny", "cancel", "stop"] {
        peer.updates.clear();
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":"main","text":action}),
                )
                .await,
        );
        let mut request = permission(&mut peer).await;
        let notice = client
            .next_notice(|n| n["method"] == "approval.request")
            .await;
        let turn = state
            .recorded_turns
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .turn_id
            .clone();
        assert_eq!(
            notice["params"]["source"],
            json!({"kind":"turn","turn_id":turn})
        );
        assert_eq!(peer.states(), ["running", "requires_action"]);
        if action == "allow" {
            peer.finish().await;
            peer = Peer::connect(&server).await;
            peer.initialize().await;
            peer.ok("session/resume", resume.clone()).await;
            let replay = permission(&mut peer).await;
            assert_eq!(request["params"], replay["params"]);
            request = replay;
            assert_eq!(peer.states(), ["requires_action"]);
        }
        peer.updates.clear();
        match action {
            "cancel" => peer.notify("session/cancel", json!({"sessionId":id})).await,
            "stop" => assert_ok(&client.rpc("session.stop", json!({"sessionId":id})).await),
            _ => {
                let option = if action == "allow" {
                    "allow_once"
                } else {
                    "reject_once"
                };
                peer.answer_interaction(
                    &request,
                    json!({"outcome":{"outcome":"selected","optionId":option}}),
                )
                .await;
            }
        }
        let stopping = matches!(action, "cancel" | "stop");
        let mut withdrawn = false;
        while !peer.updates.iter().any(|u| u["state"] == "idle") || (stopping && !withdrawn) {
            let frame = peer.read().await;
            if frame["method"] == "$/cancel_request" {
                assert_eq!(frame["params"]["requestId"], request["id"]);
                withdrawn = true;
            } else {
                peer.update(frame);
            }
        }
        assert!(
            peer.updates
                .iter()
                .all(|u| u["sessionUpdate"] != "tool_call_update")
        );
        let events = dim_agent_runtime::testing::branch_events(&session, "main", ..)
            .await
            .unwrap();
        let approval_id = notice["params"]["requestId"].as_str().unwrap();
        let source = events.iter().find_map(|event| match &event.kind {
            EventKind::ApprovalRequest(data) if data.approval_id == approval_id => {
                Some(&data.source)
            }
            _ => None,
        });
        assert_eq!(source, Some(&ApprovalSource::Turn { turn_id: turn }));
        if stopping {
            let cancelled = client
                .next_notice(|n| n["method"] == "approval.cancelled")
                .await;
            assert_eq!(cancelled["params"]["requestId"], approval_id);
            assert!(events.iter().any(
                |event| matches!(&event.kind, EventKind::ApprovalCancelled(data)
                if data.approval_id == approval_id)
            ));
        } else {
            assert_eq!(peer.states(), ["running", "idle"]);
            let decision = state
                .last_approval
                .lock()
                .unwrap()
                .clone()
                .unwrap()
                .decision;
            assert_eq!(
                decision,
                if action == "allow" {
                    ExternalApprovalDecision::Allow
                } else {
                    ExternalApprovalDecision::Deny
                }
            );
        }
    }
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_followups_wait_for_release_and_can_be_withdrawn() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local_version(&server, &[APPROVAL_TURN_FEATURE], 3).await;
    let state = MockDriverState::new("mock", MockTurnBehavior::RequestApproval);
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let mut peer = Peer::connect(&server).await;
    peer.ok(
        "initialize",
        json!({"protocolVersion":2,"info":{"name":"test","version":"1"},
        "capabilities":{"_meta":{"ai.lody/fork_at_turn":{"version":1}}}}),
    )
    .await;
    peer.ok("session/resume", json!({"sessionId":id,"cwd":dir.path()}))
        .await;
    peer.updates.clear();
    let prompt = |text: &str| json!({"sessionId":id,"prompt":[{"type":"text","text":text}]});
    peer.ok("session/prompt", prompt("open")).await;
    let first = permission(&mut peer).await;
    let mut queued = Vec::new();
    for text in ["withdraw", "follow"] {
        let request = peer.send("session/prompt", prompt(text)).await;
        let input = client
            .next_notice(|frame| {
                let event = &frame["params"]["event"];
                frame["method"] == "session.event"
                    && event["type"] == "input"
                    && event["name"] == "message"
                    && event["data"]["user"]["content"][0]["text"] == text
            })
            .await;
        let event = &input["params"]["event"];
        assert_eq!(event["data"]["mode"], "queue");
        queued.push((request, event["id"].clone()));
    }
    peer.ok("session/list", json!({})).await;
    let [(withdraw, deleted), (follow, mid)] = queued.try_into().unwrap();
    assert!(
        peer.updates
            .iter()
            .all(|u| u["messageId"] != deleted && u["messageId"] != mid)
    );
    peer.notify("$/cancel_request", json!({"requestId":withdraw}))
        .await;
    assert_eq!(peer.reply(withdraw).await["error"]["code"], -32800);
    assert_eq!(state.recorded_turns.lock().unwrap().len(), 1);
    let allow = json!({"outcome":{"outcome":"selected","optionId":"allow_once"}});
    peer.answer_interaction(&first, allow.clone()).await;
    assert_eq!(peer.reply(follow).await["result"]["messageId"], mid);
    assert_eq!(peer.states().last(), Some(&"idle"));
    let second = permission(&mut peer).await;
    peer.answer_interaction(&second, allow).await;
    while peer
        .states()
        .iter()
        .filter(|&&state| state == "idle")
        .count()
        < 2
    {
        let frame = peer.read().await;
        peer.update(frame);
    }
    let index = |field: &str, value: &Value| {
        peer.updates
            .iter()
            .position(|u| u[field] == *value)
            .unwrap()
    };
    assert!(index("sessionUpdate", &json!("agent_message_chunk")) < index("messageId", &mid));
    assert!(index("state", &json!("idle")) < index("messageId", &mid));
    assert!(peer.updates.iter().all(|u| u["messageId"] != deleted));
    let messages = |peer: &Peer| {
        peer.updates
            .iter()
            .filter(|u| u["messageId"] == mid)
            .cloned()
            .collect::<Vec<_>>()
    };
    let live = messages(&peer);
    assert_eq!(live.len(), 2);
    assert!(live[0].get("_meta").is_none());
    assert!(live[1].get("content").is_none());
    assert_eq!(
        live[1]["_meta"]["ai.lody/turn_id"],
        state.recorded_turns.lock().unwrap()[1].turn_id
    );
    peer.updates.clear();
    peer.ok(
        "session/resume",
        json!({"sessionId":id,"cwd":dir.path(),"replayFrom":{"type":"start"}}),
    )
    .await;
    assert_eq!(messages(&peer), live);
    assert!(peer.updates.iter().all(|u| u["messageId"] != deleted));
    peer.finish().await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_sessions_reject_client_system_instructions_before_setup() {
    reject_fork_instructions(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_external_sessions_reject_fork_instructions() {
    reject_fork_instructions(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

async fn reject_fork_instructions(postgres: Option<std::path::PathBuf>) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let home = dir.path().canonicalize().unwrap();
    let server = start_instruction_server_with(&home, None, postgres).await;
    let work = home.join("work");
    let mut client = RpcClient::connect_local_version(&server, &[APPROVAL_TURN_FEATURE], 3).await;
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: MockDriverState::new("mock", MockTurnBehavior::RequestApproval),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, &work, Some("external:mock")).await;
    let mut observer = RpcClient::connect_local_version(&server, &[], 3).await;
    assert_ok(&observer.rpc("session.attention.watch", json!({})).await);
    let denied = client
        .rpc(
            "session.fork",
            json!({
                "sessionId":id,"at":0,"appendSystemPrompt":"additional instructions"
            }),
        )
        .await;
    assert_eq!(denied["error"]["code"], -32602, "{denied}");
    assert!(
        denied["error"]["message"]
            .as_str()
            .unwrap()
            .contains("External")
    );
    let all = observer
        .rpc("session.summaries", json!({"includeClosed":true}))
        .await;
    assert_eq!(all["result"].as_array().unwrap().len(), 1);
    assert!(observer.notices.is_empty(), "{:?}", observer.notices);
    for v2 in [false, true] {
        let mut peer = Peer::connect_as(&server, Some("external:mock".into())).await;
        if v2 {
            peer.initialize().await;
        } else {
            peer.ok(
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await;
        }
        for method in [
            "session/new",
            "session/load",
            "session/resume",
            "session/fork",
        ] {
            if v2 && method == "session/load" {
                continue;
            }
            let mut args = json!({"cwd":&work,"mcpServers":[],"systemPrompt":{
                "mode":"append","content":[{"type":"text","text":"additional instructions"}]}});
            if method != "session/new" {
                args["sessionId"] = json!(id);
            }
            let token = peer.send(method, args).await;
            let frame = peer.read().await;
            assert_eq!(frame["id"], token);
            assert_eq!(frame["error"]["code"], -32602, "{method}: {frame}");
            assert!(
                frame["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("external"),
                "{frame}"
            );
        }
        let all = client
            .rpc(
                "session.summaries",
                json!({"includeClosed":true,"archived":"include"}),
            )
            .await;
        assert_ok(&all);
        assert_eq!(all["result"].as_array().unwrap().len(), 1);
        peer.ok(
            "session/resume",
            json!({"sessionId":id,"cwd":&work,"mcpServers":[]}),
        )
        .await;
        peer.finish().await;
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn external_directory_server() -> (
    tempfile::TempDir,
    RunningServer,
    RpcClient,
    rutis::host::FiberView,
) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let home = dir.path().canonicalize().unwrap();
    let server = start_instruction_server(&home).await;
    let mut client = RpcClient::connect_local_version(&server, &[], 3).await;
    assert!(
        client
            .features
            .iter()
            .any(|s| s == "session.additionalDirectories")
    );
    let plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: MockDriverState::new("mock", MockTurnBehavior::RequestApproval),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    (dir, server, client, plugin)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_sessions_reject_additional_directories_before_publication() {
    let (dir, server, mut client, _plugin) = external_directory_server().await;
    let work = dir.path().canonicalize().unwrap().join("work");
    let extra = tempfile::tempdir_in("/tmp").unwrap();
    let create = json!({"cwd":work,"agentId":"external:mock","additionalDirectories":[]});
    let created = client.rpc("session.create", create.clone()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let fork = json!({"sessionId":id,"at":0,"additionalDirectories":[]});
    let replace = json!({"sessionId":id,"directories":[]});
    let set = "session.additional_directories.set";
    let mut observer = RpcClient::connect_local_version(&server, &[], 3).await;
    assert_ok(&observer.rpc("session.attention.watch", json!({})).await);
    for (method, mut params, key) in [
        ("session.create", create, "additionalDirectories"),
        ("session.fork", fork.clone(), "additionalDirectories"),
        (set, replace.clone(), "directories"),
    ] {
        params[key] = json!([extra.path()]);
        let denied = client.rpc(method, params).await;
        assert_eq!(denied["error"]["code"], -32602, "{method}: {denied}");
        assert!(
            denied["error"]["message"]
                .as_str()
                .unwrap()
                .contains("External agent"),
            "{denied}"
        );
    }
    let all = observer
        .rpc(
            "session.summaries",
            json!({"includeClosed":true,"archived":"include"}),
        )
        .await;
    assert_eq!(all["result"].as_array().unwrap().len(), 1);
    assert!(observer.notices.is_empty(), "{:?}", observer.notices);
    assert_ok(&client.rpc(set, replace).await);
    assert_ok(&client.rpc("session.fork", fork).await);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_gateway_does_not_offer_additional_directories() {
    let (dir, server, mut client, _plugin) = external_directory_server().await;
    let work = dir.path().canonicalize().unwrap().join("work");
    let extra = tempfile::tempdir_in("/tmp").unwrap();
    let id = create_attached_session(&mut client, &work, Some("external:mock")).await;
    for v2 in [false, true] {
        let mut peer = Peer::connect_as(&server, Some("external:mock".into())).await;
        let caps = if v2 {
            peer.initialize().await["capabilities"]["session"].clone()
        } else {
            peer.ok(
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await["agentCapabilities"]["sessionCapabilities"]
                .clone()
        };
        assert!(
            caps.is_object() && caps.get("additionalDirectories").is_none(),
            "{caps}"
        );
        for method in [
            "session/new",
            "session/resume",
            "session/load",
            "session/fork",
            "session/options",
        ] {
            if (v2 && method == "session/load")
                || (method == "session/options" && (!v2 || caps.get("options").is_none()))
            {
                continue;
            }
            let mut args =
                json!({"cwd":work,"mcpServers":[],"additionalDirectories":[extra.path()]});
            if !matches!(method, "session/new" | "session/options") {
                args["sessionId"] = json!(id);
            }
            let token = peer.send(method, args).await;
            let denied = peer.reply(token).await;
            assert_eq!(denied["error"]["code"], -32602, "{method}: {denied}");
            assert_eq!(
                denied["error"]["data"]["code"], "unsupported_additional_directories",
                "{method}: {denied}"
            );
        }
        peer.ok(
            "session/resume",
            json!({"sessionId":id,"cwd":work,"mcpServers":[],"additionalDirectories":[]}),
        )
        .await;
        peer.finish().await;
    }
    server.shutdown();
    server.join().await.unwrap();
}
