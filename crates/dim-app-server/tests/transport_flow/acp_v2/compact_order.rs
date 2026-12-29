use super::super::super::branch_context::{CompactionGate, launch_context};
use super::*;
use std::os::unix::fs::PermissionsExt;
use tokio::net::UnixListener;

#[derive(Clone, Copy, PartialEq)]
enum Order {
    ReplyFirst,
    CancelAfterAcceptance,
    CancelAfterReply,
    StopAfterCompletion,
}

struct Relay {
    stop: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    _dir: tempfile::TempDir,
    held: mpsc::UnboundedReceiver<(&'static str, String)>,
    release: mpsc::UnboundedSender<String>,
    forward: tokio::task::JoinHandle<()>,
}

fn intercept(
    line: String,
    starts: &mut usize,
    order: Order,
    send: &mpsc::UnboundedSender<(&'static str, String)>,
) -> Option<String> {
    let frame: Value = serde_json::from_str(&line).unwrap();
    let event = &frame["params"]["event"];
    let wait = match frame["result"]["outcome"].as_str() {
        Some("withdrawn") => Some("withdraw"),
        _ => match frame["result"]["status"].as_str() {
            Some("completed") => Some("reply"),
            _ if frame["params"]["item"]["name"] == "compaction" => Some("end"),
            _ if order == Order::CancelAfterReply && *starts == 1 && event["name"] == "compact" => {
                Some("accepted")
            }
            _ if event["name"] == "compaction-start" => {
                *starts += 1;
                (*starts == 2).then_some("start")
            }
            _ => None,
        },
    };
    if let Some(key) = wait {
        send.send((key, line)).unwrap();
        return None;
    }
    if *starts == 1 && event["name"] == "message" {
        send.send(("input", event["id"].as_str().unwrap().into()))
            .unwrap();
    }
    if event["name"] == "deleted" {
        send.send(("deleted", String::new())).unwrap();
    }
    Some(line)
}

impl Relay {
    async fn connect(server: &RunningServer, order: Order) -> (Self, Peer) {
        let dir = private_temp_dir("acp-compact-");
        let endpoint = dir.path().join("relay");
        let listener = UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let server = server.unix_path.clone().unwrap();
        let (stops, stop) = mpsc::unbounded_channel();
        let (send, held) = mpsc::unbounded_channel();
        let (release, mut released) = mpsc::unbounded_channel::<String>();
        let forward = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut native = UnixStream::connect(server).await.unwrap();
            let (requests, mut writer) = client.split();
            let (reader, mut upstream) = native.split();
            let requests = async {
                let mut lines = BufReader::new(requests).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    let request: Value = serde_json::from_str(&line).unwrap();
                    if request["method"] == "session.stop"
                        && request["params"].get("submissionId").is_none()
                    {
                        let (resume, wait) = oneshot::channel();
                        stops.send(resume).unwrap();
                        if order == Order::StopAfterCompletion {
                            wait.await.unwrap();
                        }
                    }
                    upstream
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .unwrap();
                }
            };
            let mut lines = BufReader::new(reader).lines();
            let responses = async {
                let mut starts = 0;
                loop {
                    let line = tokio::select! {
                        Some(line) = released.recv() => line,
                        result = lines.next_line() => {
                            let Some(line) = result.unwrap() else { break };
                            let Some(line) = intercept(line, &mut starts, order, &send) else {
                                continue;
                            };
                            line
                        }
                    };
                    writer
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .unwrap();
                }
            };
            tokio::select! {
                _ = requests => {},
                _ = responses => {},
            }
        });
        let peer = Peer::connect_to(endpoint, None).await;
        (
            Self {
                _dir: dir,
                stop,
                held,
                release,
                forward,
            },
            peer,
        )
    }

    async fn pair(&mut self, left: &str, right: &str) -> (String, String) {
        let (key, line) = self.held.recv().await.unwrap();
        if key == left {
            (line, self.next(right).await)
        } else {
            assert_eq!(key, right);
            (self.next(left).await, line)
        }
    }

    async fn next(&mut self, key: &str) -> String {
        let (actual, line) = self.held.recv().await.unwrap();
        assert_eq!(actual, key, "{line}");
        line
    }
}

async fn ordered_cancel(order: Order) {
    let gate = Arc::new(CompactionGate::default());
    let server = launch_context(Some(gate.clone())).await;
    let (mut relay, mut peer) = Relay::connect(&server, order).await;
    peer.initialize().await;
    let home = temp_dir("acp-compact-");
    let opened = peer.ok("session/new", json!({"cwd":home.path()})).await;
    let id = opened["sessionId"].as_str().unwrap();
    for n in 1..=4 {
        peer.ok(
            "session/prompt",
            prompt(id, &format!("{}-{n}", "hello ".repeat(24))),
        )
        .await;
        peer.ended(n).await;
    }
    peer.updates.clear();
    let session = server.agent().unwrap().get_session(id).unwrap();
    let mut other = Client::new_version(&server, false, 3).await;
    let from = session.sequence("main").unwrap();
    peer.ok("session/prompt", prompt(id, "/compact")).await;
    gate.ready.notified().await;
    let msg = peer.send("session/prompt", prompt(id, "held")).await;
    let old = relay.next("input").await;
    let updated = other
        .rpc(
            "session.input.update",
            json!({"sessionId":id,"branchId":"main","inputId":old,
        "user":{"content":[{"type":"text","text":"real edit"}]}}),
        )
        .await;
    assert_eq!(updated["result"]["status"], "updated", "{updated}");
    relay.next("input").await;
    relay.next("deleted").await;
    peer.ok("session/list", json!({})).await;
    peer.notify("session/cancel", json!({"sessionId":id})).await;
    let (withdraw, _) = relay.pair("withdraw", "deleted").await;
    gate.proceed.notify_one();
    let (end, reply) = relay.pair("end", "reply").await;
    let (ready, resume) = dim_acp::lookup_gate::install(format!("command-reply:{id}"));
    let release = relay.release.clone();
    let complete = async move {
        release.send(reply).unwrap();
        ready.await.unwrap();
        resume.send(()).unwrap();
    };
    let target = json!({"sessionId":id,"branchId":"main"});
    let mut delayed_stop = None;
    match order {
        Order::CancelAfterAcceptance | Order::StopAfterCompletion => {
            relay.release.send(end).unwrap();
            peer.ok("session/list", json!({})).await;
            let b = other.send("session.context.compact", target).await;
            let start = relay.next("start").await;
            if order == Order::StopAfterCompletion {
                relay.release.send(start.clone()).unwrap();
            }
            peer.ok("session/list", json!({})).await;
            peer.notify("session/cancel", json!({"sessionId":id})).await;
            peer.ok("session/list", json!({})).await;
            gate.ready.notified().await;
            if order == Order::CancelAfterAcceptance {
                relay.release.send(start).unwrap();
                complete.await;
                relay.release.send(withdraw).unwrap();
                assert_eq!(peer.reply(msg).await["error"]["code"], -32800);
                let result = other.response(b).await;
                assert_eq!(
                    result["error"]["data"]["appError"], "compaction_cancelled",
                    "{result}"
                );
                peer.ended(1).await;
            } else {
                relay.release.send(withdraw).unwrap();
                assert_eq!(peer.reply(msg).await["error"]["code"], -32800);
                let resume_stop = relay.stop.recv().await.unwrap();
                gate.proceed.notify_one();
                assert_eq!(other.response(b).await["result"]["status"], "completed");
                let end_b = relay.next("end").await;
                relay.release.send(end_b).unwrap();
                complete.await;
                peer.ended(1).await;
                delayed_stop = Some(resume_stop);
            }
        }
        Order::CancelAfterReply => {
            complete.await;
            peer.notify("session/cancel", json!({"sessionId":id})).await;
            peer.ok("session/list", json!({})).await;
            let b = other.send("session.context.compact", target).await;
            let accepted = relay.next("accepted").await;
            let start = relay.next("start").await;
            gate.ready.notified().await;
            relay.release.send(withdraw).unwrap();
            assert_eq!(peer.reply(msg).await["error"]["code"], -32800);
            peer.ok("session/list", json!({})).await;
            assert!(relay.stop.try_recv().is_err());
            relay.release.send(end).unwrap();
            relay.release.send(accepted).unwrap();
            relay.release.send(start).unwrap();
            peer.ended(1).await;
            gate.proceed.notify_one();
            assert_eq!(other.response(b).await["result"]["status"], "completed");
            let end_b = relay.next("end").await;
            relay.release.send(end_b).unwrap();
            peer.ended(2).await;
            assert!(relay.stop.try_recv().is_err());
        }
        Order::ReplyFirst => {
            complete.await;
            relay.release.send(end).unwrap();
            peer.ended(1).await;
            relay.release.send(withdraw).unwrap();
            assert_eq!(peer.reply(msg).await["error"]["code"], -32800);
        }
    }
    let next = order == Order::CancelAfterAcceptance;
    let reason = peer
        .updates
        .iter()
        .find_map(|u| u["stopReason"].as_str())
        .unwrap();
    assert_eq!(reason, if next { "cancelled" } else { "end_turn" });
    let events = branch_events(&session, "main", from + 1..).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
            .count(),
        usize::from(next)
    );
    if let Some(resume) = delayed_stop {
        resume.send(()).unwrap();
        peer.ok("session/list", json!({})).await;
    }
    peer.finish().await;
    relay.forward.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn cancel_after_the_next_acceptance_survives_the_previous_reply() {
    tokio::time::timeout(
        Duration::from_secs(12),
        ordered_cancel(Order::CancelAfterAcceptance),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn successful_reply_before_the_end_notice_preserves_completion() {
    tokio::time::timeout(Duration::from_secs(12), ordered_cancel(Order::ReplyFirst))
        .await
        .unwrap();
}

#[tokio::test]
async fn cancel_after_success_before_the_notice_spares_another_client() {
    tokio::time::timeout(
        Duration::from_secs(12),
        ordered_cancel(Order::CancelAfterReply),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_stop_in_transit_does_not_change_two_successful_compactions() {
    tokio::time::timeout(
        Duration::from_secs(12),
        ordered_cancel(Order::StopAfterCompletion),
    )
    .await
    .unwrap();
}
