use super::*;
use dim_agent_capabilities::session_broadcast::{
    SessionBroadcast, SessionBroadcastEvent, session_channel,
};
use dim_agent_runtime::testing::chain_events;
use dim_agent_runtime::{Dispatcher, SessionScope};
use dim_agent_types::ContentBlock;
use tokio::sync::Notify;

const BUSY_INPUT: &str = "tool:wait {\"millis\":60000}";
const OVERLAP_INPUT: &str = "overlap pinned input";
const TAIL_INPUT: &str = "overlap tail input";

struct OverlapProbe {
    entered: Notify,
    release: Notify,
    gated: AtomicBool,
    copy_observed: Notify,
    copies: std::sync::Mutex<Vec<u64>>,
}
impl Default for OverlapProbe {
    fn default() -> Self {
        Self {
            entered: Notify::new(),
            release: Notify::new(),
            gated: AtomicBool::new(false),
            copy_observed: Notify::new(),
            copies: std::sync::Mutex::new(Vec::new()),
        }
    }
}
impl OverlapProbe {
    fn has_copy(&self, sequence: u64) -> bool {
        self.copies.lock().unwrap().contains(&sequence)
    }
}

fn input_text(record: &SessionBroadcastEvent) -> Option<&str> {
    let SessionBroadcastEvent::Event { event, .. } = record else {
        return None;
    };
    let EventKind::InputMessage(data) = &event.kind else {
        return None;
    };
    let user = data.user.as_ref()?;
    match user.content.as_slice() {
        [ContentBlock::Text { text }] => Some(text.as_str()),
        _ => None,
    }
}

struct OverlapProbeSessionPlugin {
    probe: Arc<OverlapProbe>,
    identity: rutis::host::Key<SessionScope>,
}
impl OverlapProbeSessionPlugin {
    fn new(names: &dim_agent_runtime::Names<'_>, probe: Arc<OverlapProbe>) -> rutis::Result<Self> {
        Ok(Self {
            probe,
            identity: names.key()?,
        })
    }
}
impl rutis::host::DynPlugin for OverlapProbeSessionPlugin {
    fn name(&self) -> &str {
        "test.attach-overlap-observer"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.identity.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let identity = ctx.require_at(&self.identity)?;
            let probe = self.probe.clone();
            let listener = ctx
                .listen::<SessionBroadcast>()
                .name(session_channel(&identity.session_id()))
                .on(move |event, _| {
                    if input_text(&event.record).is_some()
                        && let SessionBroadcastEvent::Event { event, .. } = &event.record
                    {
                        probe.copies.lock().unwrap().push(event.sequence);
                        probe.copy_observed.notify_one();
                    }
                    async { Ok(None) }
                })?;
            ctx.effect(move || async move { Ok(listener.dispose().await?) })?;
            Ok(rutis::host::Effect::Done)
        })
    }
}

struct OverlapProbePlugin {
    probe: Arc<OverlapProbe>,
    dispatcher: rutis::host::Key<Dispatcher>,
}
impl OverlapProbePlugin {
    fn new(names: &dim_agent_runtime::Names<'_>, probe: Arc<OverlapProbe>) -> rutis::Result<Self> {
        Ok(Self {
            probe,
            dispatcher: names.key()?,
        })
    }
}
impl rutis::host::DynPlugin for OverlapProbePlugin {
    fn name(&self) -> &str {
        "test.attach-overlap-probe"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.dispatcher.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let probe = self.probe.clone();
            dispatcher.listen(
                ctx,
                "attach-overlap-gate".to_owned(),
                vec!["input/message".to_owned()],
                Arc::new(move |event| {
                    let gate = matches!(
                        &event.kind,
                        EventKind::InputMessage(data)
                            if matches!(
                                data.user.as_ref().map(|user| user.content.as_slice()),
                                Some([ContentBlock::Text { text }]) if text == BUSY_INPUT
                            )
                    ) && !probe.gated.swap(true, Ordering::SeqCst);
                    let probe = probe.clone();
                    Box::pin(async move {
                        if gate {
                            probe.entered.notify_one();
                            probe.release.notified().await;
                        }
                        Ok(())
                    })
                }),
            )?;
            Ok(rutis::host::Effect::Done)
        })
    }
}

async fn chain_input_sequence(session: &dim_agent_runtime::Session, text: &str) -> u64 {
    settled("the queued input reaches the chain", async {
        loop {
            let events = chain_events(session, "main", ..).await.unwrap();
            if let Some(sequence) = events.iter().find_map(|event| {
                match &event.kind {
                EventKind::InputMessage(data)
                    if data
                        .user
                        .as_ref()
                        .map(|user| user.content.as_slice())
                        .is_some_and(|content| {
                            matches!(content, [ContentBlock::Text { text: found }] if found == text)
                        }) =>
                {
                    Some(event.sequence)
                }
                _ => None,
            }
            }) {
                return sequence;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
}

async fn copy_reaches(probe: &OverlapProbe, sequence: u64) {
    settled("the overlapping broadcast copies", async {
        while !probe.has_copy(sequence) {
            probe.copy_observed.notified().await;
        }
    })
    .await;
}

async fn submit_input(client: &mut Client, sid: &str, text: &str) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"text":text,"mode":"queue"}),
            )
            .await,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_attach_buffers_the_history_and_live_overlap_until_the_reply() {
    let probe = Arc::new(OverlapProbe::default());
    let probe_plugin = probe.clone();
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        ServerConfig::default(),
        move |builder| {
            builder.require_feature(
                Feature::new("test.attach-overlap-probe")
                    .session("test.attach-overlap-observer", {
                        let probe = probe_plugin.clone();
                        move |names| {
                            Ok(Box::new(OverlapProbeSessionPlugin::new(
                                names,
                                probe.clone(),
                            )?))
                        }
                    })
                    .branch("test.attach-overlap-probe", move |names| {
                        Ok(Box::new(OverlapProbePlugin::new(
                            names,
                            probe_plugin.clone(),
                        )?))
                    }),
            );
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 1).await;
    let created = client.rpc("session.create", create(json!(["wait"]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&sid).unwrap();

    assert_ok(
        &client
            .rpc("session.submit", json!({"sessionId":sid,"text":BUSY_INPUT}))
            .await,
    );
    settled(
        "the gate holds the busy input inside the dispatch pipeline",
        probe.entered.notified(),
    )
    .await;

    submit_input(&mut client, &sid, OVERLAP_INPUT).await;
    let input_sequence = chain_input_sequence(&session, OVERLAP_INPUT).await;
    submit_input(&mut client, &sid, TAIL_INPUT).await;
    let tail_sequence = chain_input_sequence(&session, TAIL_INPUT).await;
    assert!(
        tail_sequence > input_sequence,
        "the queued inputs commit in order: {input_sequence} then {tail_sequence}"
    );

    let hold = server
        .hold_next_attach_publish()
        .expect("the ConnectionHub exists");
    let attach = client
        .send("session.attach", json!({"sessionId":sid}))
        .await;
    settled("the attach registers its listener", hold.entered.notified()).await;
    probe.release.notify_one();
    copy_reaches(&probe, tail_sequence).await;
    hold.release.notify_one();
    let attached = client.response(attach).await;
    assert_ok(&attached);
    let pin = attached["result"]["sequence"].as_u64().unwrap();
    assert!(
        pin >= tail_sequence,
        "the overlap inputs are already in the record the attach read: pin {pin}, tail sequence {tail_sequence}"
    );
    let ahead = client
        .notices
        .iter()
        .filter(|notice| notice["method"] == "session.event")
        .count();
    assert_eq!(
        ahead, 0,
        "buffered copies must not reach the client ahead of the attach reply: {:?}",
        client.notices
    );

    assert_ok(&client.rpc("session.close", json!({"sessionId":sid})).await);
    client.notice("session.closed").await;

    let copies: Vec<Value> = client
        .notices
        .iter()
        .filter(|notice| notice["method"] == "session.event")
        .filter(|notice| {
            notice["params"]["event"]["sequence"]
                .as_u64()
                .is_some_and(|sequence| sequence <= pin)
        })
        .map(|notice| notice["params"]["event"].clone())
        .skip(ahead)
        .collect();
    assert!(
        copies
            .iter()
            .any(|event| event["sequence"].as_u64() == Some(input_sequence)),
        "the overlap input is pushed to the listener after the reply: {copies:?}"
    );
    let copy_sequences: Vec<u64> = copies
        .iter()
        .filter_map(|event| event["sequence"].as_u64())
        .collect();
    let mut unique = copy_sequences.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        copy_sequences.len(),
        unique.len(),
        "no overlapping copy repeats: {copy_sequences:?}"
    );
    assert!(
        copies.iter().all(|event| event["type"] != "stop"),
        "the v1 projection keeps filtering stop events"
    );

    let history = chain_events(&session, "main", ..).await.unwrap();
    assert!(
        history
            .iter()
            .any(|event| matches!(event.kind, EventKind::TurnEnd(_))),
        "the busy close settles the terminal state"
    );
    let business: Vec<_> = history
        .iter()
        .filter(|event| !event.kind.key().starts_with("stop/"))
        .cloned()
        .collect();
    let expected = v1_events(&business, pin);
    let through = expected
        .last()
        .expect("the busy close projects events after the pin")["sequence"]
        .as_u64()
        .unwrap();
    let merged = receive_events_through(&mut client, pin, through).await;
    assert_eq!(
        merged, expected,
        "live copies merge into the history pin without loss or duplication"
    );
    let sequences: Vec<u64> = merged
        .iter()
        .filter_map(|event| event["sequence"].as_u64())
        .collect();
    for window in sequences.windows(2) {
        assert!(
            window[1] > window[0],
            "merged copies keep commit order: {sequences:?}"
        );
    }
    assert!(
        merged.iter().all(|event| event["type"] != "stop"),
        "the v1 projection keeps filtering stop events after the pin"
    );
    server.shutdown();
    server.join().await.unwrap();
}
