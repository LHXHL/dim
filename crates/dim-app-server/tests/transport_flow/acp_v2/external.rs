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
