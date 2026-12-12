use super::*;
use dim_agent_capabilities::session_broadcast::{
    SessionBroadcast, SessionBroadcastEvent, SessionNotice, session_channel,
};
use dim_agent_runtime::testing::chain_events;
use dim_agent_runtime::{Dispatcher, SessionScope};
use dim_agent_types::ContentBlock;
use tokio::sync::Notify;

const BUSY_INPUT: &str = "tool:wait {\"millis\":60000}";
const HOLD_INPUT: &str = "overlap gate before window";
const WINDOW_INPUT: &str = "overlap window input";
const GATE_LIVE_INPUT: &str = "overlap gate before live";
const OVERLAP_INPUT: &str = "overlap pinned input";
const WITNESS_NOTICE: &str = "attach-overlap-witness";

struct OverlapProbe {
    entered: std::sync::Mutex<Vec<&'static str>>,
    gate_entered: Notify,
    release: Notify,
    copies: std::sync::Mutex<Vec<u64>>,
    copy_observed: Notify,
    witness_seen: AtomicBool,
    witness: Notify,
}
impl Default for OverlapProbe {
    fn default() -> Self {
        Self {
            entered: std::sync::Mutex::new(Vec::new()),
            gate_entered: Notify::new(),
            release: Notify::new(),
            copies: std::sync::Mutex::new(Vec::new()),
            copy_observed: Notify::new(),
            witness_seen: AtomicBool::new(false),
            witness: Notify::new(),
        }
    }
}
impl OverlapProbe {
    fn gate(&self, text: &'static str) -> bool {
        self.entered.lock().unwrap().push(text);
        self.gate_entered.notify_one();
        true
    }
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

const PRODUCT_KINDS: &[&str] = &[
    "input/message",
    "input/applied",
    "input/consumed",
    "exec/started",
    "exec/ended",
    "permission/changed",
    "stop/interrupt",
    "turn/start",
    "turn/end",
    "context/configured",
    "context/scope",
    "model/usage",
    "step/model-start",
    "step/thinking",
    "step/text",
    "step/tool-use",
    "step/model-output-end",
    "step/tool-call",
    "step/tool-start",
    "step/tool-completed",
    "branch/create",
    "branch/start",
    "branch/create-failed",
    "collaboration/request",
    "collaboration/cancel",
    "collaboration/close",
    "collaboration/message",
    "collaboration/delivered",
    "collaboration/result",
    "step/tool-use-start",
    "step/provider-tool",
    "step/source",
    "input/withdraw",
    "input/deleted",
    "context/compact",
    "context/compaction-start",
    "context/compaction",
    "branch/end",
    "branch/ended",
    "branch/default",
    "session/forked",
];

fn v3_visible(event: &dim_agent_types::AgentEvent) -> bool {
    event.parent_call_id.is_none()
        && (PRODUCT_KINDS.contains(&event.kind.key())
            || matches!(&event.kind, EventKind::ToolResult(_)))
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
            let emitter = ctx.clone();
            let session_id = identity.session_id();
            let listener = ctx
                .listen::<SessionBroadcast>()
                .name(session_channel(&identity.session_id()))
                .on(move |event, _| {
                    let text = input_text(&event.record).map(str::to_owned);
                    if let SessionBroadcastEvent::Event { event, .. } = &event.record
                        && let Some(text) = text
                    {
                        let window_copy = text == WINDOW_INPUT;
                        probe.copies.lock().unwrap().push(event.sequence);
                        probe.copy_observed.notify_one();
                        if window_copy {
                            dim_agent_capabilities::session_broadcast::notify(
                                &emitter,
                                &session_id,
                                SessionNotice {
                                    source: "test.attach-overlap-observer".to_owned(),
                                    kind: WITNESS_NOTICE.to_owned(),
                                    data: Value::Null,
                                },
                            );
                        }
                    }
                    if let SessionBroadcastEvent::Notice(notice) = &event.record
                        && notice.kind == WITNESS_NOTICE
                    {
                        probe.witness_seen.store(true, Ordering::SeqCst);
                        probe.witness.notify_one();
                    }
                    async { Ok(None) }
                })?;
            ctx.effect(move || async move { Ok(listener.dispose().await?) })?;
            Ok(rutis::host::Effect::Done)
        })
    }
}

struct OverlapGatePlugin {
    probe: Arc<OverlapProbe>,
    dispatcher: rutis::host::Key<Dispatcher>,
}
impl OverlapGatePlugin {
    fn new(names: &dim_agent_runtime::Names<'_>, probe: Arc<OverlapProbe>) -> rutis::Result<Self> {
        Ok(Self {
            probe,
            dispatcher: names.key()?,
        })
    }
}
impl rutis::host::DynPlugin for OverlapGatePlugin {
    fn name(&self) -> &str {
        "test.attach-overlap-gate"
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
                    let gate = match &event.kind {
                        EventKind::InputMessage(data) => data
                            .user
                            .as_ref()
                            .and_then(|user| match user.content.as_slice() {
                                [ContentBlock::Text { text }] => Some(text.as_str()),
                                _ => None,
                            })
                            .is_some_and(|text| {
                                (text == HOLD_INPUT && probe.gate(HOLD_INPUT))
                                    || (text == GATE_LIVE_INPUT && probe.gate(GATE_LIVE_INPUT))
                            }),
                        _ => false,
                    };
                    let probe = probe.clone();
                    Box::pin(async move {
                        if gate {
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
    settled("the window broadcast copies", async {
        while !probe.has_copy(sequence) {
            probe.copy_observed.notified().await;
        }
    })
    .await;
}

async fn gate_reaches(probe: &OverlapProbe, text: &'static str) {
    settled("the dispatch gate holds the pipeline", async {
        while !probe.entered.lock().unwrap().contains(&text) {
            probe.gate_entered.notified().await;
        }
    })
    .await;
}

async fn witness_reaches(probe: &OverlapProbe) {
    settled("the witness notice follows the window copy", async {
        while !probe.witness_seen.load(Ordering::SeqCst) {
            probe.witness.notified().await;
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
    use std::os::unix::fs::PermissionsExt;
    let socket_dir = tempfile::Builder::new()
        .prefix("dim-attach-overlap-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .expect("a socket directory");
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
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
            .branch("test.attach-overlap-gate", move |names| {
                Ok(Box::new(OverlapGatePlugin::new(
                    names,
                    probe_plugin.clone(),
                )?))
            }),
    );
    let server = serve(
        builder,
        ServerConfig {
            startup_timeout: Duration::from_secs(30),
            unix_path: Some(socket_dir.path().join("server.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokio::spawn(async move {
        let _socket_dir = socket_dir;
        std::future::pending::<()>().await;
    });
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!(["wait"]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&sid).unwrap();

    assert_ok(
        &client
            .rpc("session.submit", json!({"sessionId":sid,"text":BUSY_INPUT}))
            .await,
    );
    submit_input(&mut client, &sid, HOLD_INPUT).await;
    gate_reaches(&probe, HOLD_INPUT).await;

    for text in [WINDOW_INPUT, GATE_LIVE_INPUT, OVERLAP_INPUT] {
        submit_input(&mut client, &sid, text).await;
    }
    let window_sequence = chain_input_sequence(&session, WINDOW_INPUT).await;
    let gate_live_sequence = chain_input_sequence(&session, GATE_LIVE_INPUT).await;
    let overlap_sequence = chain_input_sequence(&session, OVERLAP_INPUT).await;
    assert!(
        window_sequence < gate_live_sequence && gate_live_sequence < overlap_sequence,
        "the queued inputs commit in order: {window_sequence}, {gate_live_sequence}, {overlap_sequence}"
    );

    let hold = server
        .hold_next_attach_publish()
        .expect("the ConnectionHub exists");
    let attach = client
        .send("session.attach", json!({"sessionId":sid}))
        .await;
    settled("the attach registers its listener", hold.entered.notified()).await;
    probe.release.notify_one();
    copy_reaches(&probe, window_sequence).await;
    witness_reaches(&probe).await;
    hold.release.notify_one();
    let attached = client.response(attach).await;
    assert_ok(&attached);
    let pin = attached["result"]["sequence"].as_u64().unwrap();
    assert!(
        pin >= overlap_sequence,
        "the overlap input is already in the record the attach read: pin {pin}, overlap sequence {overlap_sequence}"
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
    probe.release.notify_one();

    settled("the busy turn reaches its tool call", async {
        loop {
            let events = chain_events(&session, "main", ..).await.unwrap();
            if events
                .iter()
                .any(|event| matches!(event.kind, EventKind::ToolCall(_)))
            {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut rpc_history: Vec<Value> = Vec::new();
    let mut after = 0;
    loop {
        let page = client
            .rpc(
                "session.history",
                json!({"sessionId":sid,"branchId":"main","after":after,"limit":256,"through":pin}),
            )
            .await;
        assert_ok(&page);
        rpc_history.extend(page["result"]["events"].as_array().unwrap().iter().cloned());
        let next_after = page["result"]["nextAfter"].as_u64().unwrap();
        if page["result"]["done"].as_bool().unwrap() {
            break;
        }
        assert!(next_after > after, "history paging advances");
        after = next_after;
    }
    assert!(
        rpc_history.iter().all(|event| {
            event["sequence"]
                .as_u64()
                .is_some_and(|sequence| sequence <= pin)
        }),
        "the rpc history stays within the pin: pin {pin}, {:?}",
        rpc_history
            .iter()
            .filter_map(|event| event["sequence"].as_u64())
            .collect::<Vec<_>>()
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
        .collect();
    let copy_sequences: Vec<u64> = copies
        .iter()
        .filter_map(|event| event["sequence"].as_u64())
        .collect();
    let window_copy = copy_sequences
        .iter()
        .position(|found| *found == window_sequence);
    let overlap_copy = copy_sequences
        .iter()
        .position(|found| *found == overlap_sequence);
    assert!(
        window_copy.is_some(),
        "the window input is pushed to the listener after the reply: {copy_sequences:?}"
    );
    assert!(
        overlap_copy.is_some(),
        "the overlap input's first delivery postdates the reply: {copy_sequences:?}"
    );
    assert!(
        window_copy.unwrap() < overlap_copy.unwrap(),
        "the buffered window copy precedes the live overlap copy: {copy_sequences:?}"
    );
    let mut unique = copy_sequences.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        copy_sequences.len(),
        unique.len(),
        "no overlapping copy repeats: {copy_sequences:?}"
    );

    let history = chain_events(&session, "main", ..).await.unwrap();
    assert!(
        history
            .iter()
            .any(|event| matches!(event.kind, EventKind::TurnEnd(_))),
        "the busy close settles the terminal state"
    );
    let expected: Vec<u64> = history
        .iter()
        .filter(|event| v3_visible(event))
        .map(|event| event.sequence)
        .collect();

    let live: Vec<Value> = client
        .notices
        .iter()
        .filter(|notice| notice["method"] == "session.event")
        .filter(|notice| {
            notice["params"]["event"]["sequence"]
                .as_u64()
                .is_some_and(|sequence| sequence > pin)
        })
        .map(|notice| notice["params"]["event"].clone())
        .collect();
    let mut merged: Vec<u64> = rpc_history
        .iter()
        .filter_map(|event| event["sequence"].as_u64())
        .collect();
    merged.extend(live.iter().filter_map(|event| event["sequence"].as_u64()));
    assert_eq!(
        merged, expected,
        "the rpc history and the complete live stream merge at the pin without loss or duplication"
    );
    server.shutdown();
    server.join().await.unwrap();
}
