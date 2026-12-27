use super::deletion::{Store, session, turn};
use super::*;
use dim_agent_runtime::SessionLines;
use dim_app_server::{
    plugin_manager::session_typescript::SessionTypeScriptConfig, storage::testing::hold_title_write,
};
use futures_util::FutureExt;
use rutis::host::CtxHost;
use rutis_bridge::session::{HostDispatch, Reply};
use std::sync::OnceLock;

#[derive(Clone, Default)]
struct Metadata(Arc<OnceLock<Arc<dyn HostDispatch>>>);
struct MetadataConsumer {
    metadata: Metadata,
    service: rutis::host::Key<dyn HostDispatch>,
}
impl MetadataConsumer {
    fn new(names: &dim_agent_runtime::Names<'_>, metadata: Metadata) -> rutis::Result<Self> {
        Ok(Self {
            metadata,
            service: names.named("store")?,
        })
    }
}
impl rutis::host::DynPlugin for MetadataConsumer {
    fn name(&self) -> &str {
        "title-metadata-consumer"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.service.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let service = ctx.require_at(&self.service)?;
            let _ = self.metadata.0.set(service);
            Ok(rutis::host::Effect::Done)
        })
    }
}
impl Metadata {
    fn start(&self, method: &str, request: Value) -> Reply {
        let (method, args) = match method {
            "title" => ("metadata", json!([request["sessionId"]])),
            "setTitle" => {
                let mut args = vec![
                    request["sessionId"].clone(),
                    request["expectedRevision"].clone(),
                ];
                if let Some(title) = request.get("title") {
                    args.push(title.clone());
                }
                ("setTitle", Value::Array(args))
            }
            method => (method, json!([request])),
        };
        self.0
            .get()
            .expect("a Session injected store")
            .invoke(method, args.into())
    }
    async fn call(&self, method: &str, request: Value) -> Value {
        match self.start(method, request) {
            Ok(reply) => envelope(reply).await,
            Err(error) => failure(&error),
        }
    }
    fn spawn(&self, method: &str, request: Value) -> tokio::task::JoinHandle<Value> {
        let start = self.start(method, request);
        tokio::spawn(async move {
            match start {
                Ok(reply) => envelope(reply).await,
                Err(error) => failure(&error),
            }
        })
    }
    async fn read(&self, session: &str) -> Value {
        self.call("title", json!({"sessionId": session})).await
    }
    async fn set(&self, session: &str, expected: u64, title: Value) -> Value {
        self.call("setTitle", set_request(session, expected, title))
            .await
    }
}
async fn envelope(reply: rutis_bridge::session::Value) -> Value {
    match reply {
        rutis_bridge::session::Value::Reference(reply) if reply.is_future() => {
            match reply.wait_async().await {
                Ok(value) => match value.json().unwrap() {
                    Value::Number(revision) => ok(json!({"revision": revision})),
                    value => ok(value),
                },
                Err(error) => failure(&error),
            }
        }
        reply => panic!("store replies asynchronously: {:?}", reply.json()),
    }
}
fn failure(error: &rutis_bridge::session::Error) -> Value {
    let message = error.to_string();
    let message = message.strip_prefix("MetadataError: ").unwrap_or(&message);
    json!({"ok": false, "error": {"code": error.code(), "message": message}})
}
fn set_request(session: &str, expected: u64, title: Value) -> Value {
    json!({"sessionId": session, "expectedRevision": expected, "title": title})
}
fn ok(value: Value) -> Value {
    json!({"ok": true, "value": value})
}
fn code(reply: &Value) -> &str {
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["error"]["message"].is_string(), "{reply}");
    reply["error"]["code"].as_str().unwrap()
}
fn refused_while_closing(code: &str, message: &str) -> bool {
    code == "unavailable" || (code == "storage" && message == "SessionStore is closing")
}
fn title(text: &str, source: &str) -> Value {
    json!({"text": text, "source": source})
}
fn fields(title: Option<(&str, &str)>, revision: u64) -> Value {
    json!({
        "title": title.map(|(text, _)| text),
        "titleSource": title.map(|(_, source)| source),
        "titleRevision": revision,
    })
}

async fn serve_titles(store: &Store) -> (RunningServer, dim_agent_runtime::Agent, Metadata) {
    let metadata = Metadata::default();
    let consumer = metadata.clone();
    let (server, agent) = launch_with(Arc::new(MockTools), store.config(), move |builder| {
        builder.require_feature(
            Feature::new("title-metadata-consumer")
                .session("title-metadata-consumer", move |names| {
                    Ok(Box::new(MetadataConsumer::new(names, consumer.clone())?))
                }),
        );
    })
    .await;
    (server, agent, metadata)
}
async fn attach(client: &mut Client, session: &str) {
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": session}))
            .await,
    );
}
async fn title_notices(client: &mut Client, session: &str) -> Vec<Value> {
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": session, "branchId": "main"}),
            )
            .await,
    );
    std::mem::take(&mut client.notices)
        .into_iter()
        .filter(|value| value["method"] == "session.notice")
        .map(|value| {
            assert_eq!(value["params"]["sessionId"], session, "{value}");
            assert_eq!(value["params"]["source"], "SessionStore", "{value}");
            assert_eq!(value["params"]["kind"], "title", "{value}");
            value["params"]["data"].clone()
        })
        .collect()
}
fn listed(reply: &Value, session: &str) -> Value {
    let entry = reply["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["sessionId"] == session)
        .unwrap_or_else(|| panic!("{session} is listed: {reply}"));
    title_fields(entry)
}
fn title_fields(value: &Value) -> Value {
    json!({
        "title": value["title"],
        "titleSource": value["titleSource"],
        "titleRevision": value["titleRevision"],
    })
}
fn converged_title(attach_reply: &Value, notices: &[Value]) -> Value {
    let mut current = title_fields(&attach_reply["result"]);
    for notice in notices {
        if notice["titleRevision"].as_u64().unwrap() > current["titleRevision"].as_u64().unwrap() {
            current = title_fields(notice);
        }
    }
    current
}
async fn listed_everywhere(client: &mut Client, session: &str) -> Value {
    let summaries = client.rpc("session.summaries", json!({})).await;
    listed(&summaries, session)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_title_commits_revisions_and_announces_each_commit_once() {
    for _ in 0..3 {
        let store = Store::new();
        let (server, agent, metadata) = serve_titles(&store).await;
        let mut ipc = Client::new_version(&server, false, 3).await;
        let mut ws = Client::new_version(&server, true, 3).await;
        let sid = session(&mut ipc).await;
        attach(&mut ipc, &sid).await;
        attach(&mut ws, &sid).await;
        assert_eq!(listed_everywhere(&mut ipc, &sid).await, fields(None, 0));
        assert_eq!(
            metadata.read(&sid).await,
            ok(json!({"revision": 0, "title": null}))
        );

        let auto = title("Parser fix", "auto");
        assert_eq!(
            metadata.set(&sid, 0, auto.clone()).await,
            ok(json!({"revision": 1}))
        );
        assert_eq!(
            code(&metadata.set(&sid, 0, title("Stale", "manual")).await),
            "conflict"
        );
        let renamed = title("Renamed", "manual");
        assert_eq!(
            metadata.set(&sid, 1, renamed.clone()).await,
            ok(json!({"revision": 2}))
        );
        assert_eq!(
            metadata.read(&sid).await,
            ok(json!({"revision": 2, "title": renamed}))
        );
        assert_eq!(
            metadata.set(&sid, 2, renamed.clone()).await,
            ok(json!({"revision": 3}))
        );
        assert_eq!(
            metadata.set(&sid, 3, Value::Null).await,
            ok(json!({"revision": 4}))
        );
        assert_eq!(code(&metadata.set(&sid, 2, auto.clone()).await), "conflict");

        assert_eq!(code(&metadata.read("missing").await), "not_found");
        assert_eq!(
            code(&metadata.set("missing", 0, auto.clone()).await),
            "not_found"
        );
        for (method, request) in [
            (
                "setTitle",
                json!({"sessionId": sid, "expectedRevision": 4, "title": {"text": "x"}}),
            ),
            ("read", json!({"sessionId": sid, "branchId": "main"})),
            ("rename", json!({"sessionId": sid})),
        ] {
            assert!(
                metadata.start(method, request.clone()).is_err(),
                "{request}"
            );
        }
        assert!(
            metadata
                .0
                .get()
                .unwrap()
                .invoke("read", json!([]).into())
                .is_err()
        );
        assert_eq!(
            metadata.read(&sid).await,
            ok(json!({"revision": 4, "title": null}))
        );

        let expected = vec![
            fields(Some(("Parser fix", "auto")), 1),
            fields(Some(("Renamed", "manual")), 2),
            fields(Some(("Renamed", "manual")), 3),
            fields(None, 4),
        ];
        for client in [&mut ipc, &mut ws] {
            assert_eq!(title_notices(client, &sid).await, expected);
        }
        assert_eq!(listed_everywhere(&mut ws, &sid).await, fields(None, 4));
        assert!(agent.get_session(&sid).is_some());
        drop((ipc, ws, agent));
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_title_writers_announce_every_commit_in_revision_order() {
    const WRITERS: u64 = 4;
    const EACH: u64 = 5;
    for _ in 0..5 {
        let store = Store::new();
        let (server, _, metadata) = serve_titles(&store).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let sid = session(&mut client).await;
        attach(&mut client, &sid).await;
        let writers: Vec<_> = (0..WRITERS)
            .map(|writer| {
                let (metadata, sid) = (metadata.clone(), sid.clone());
                tokio::spawn(async move {
                    let mut committed = 0;
                    while committed < EACH {
                        let read = metadata.read(&sid).await;
                        let revision = read["value"]["revision"].as_u64().unwrap();
                        let text = format!("writer {writer}, title {committed}");
                        let reply = metadata.set(&sid, revision, title(&text, "manual")).await;
                        if reply["ok"] == true {
                            assert!(reply["value"]["revision"].as_u64().unwrap() > revision);
                            committed += 1;
                        } else {
                            assert_eq!(code(&reply), "conflict");
                        }
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.await.unwrap();
        }
        let total = WRITERS * EACH;
        let current = metadata.read(&sid).await;
        assert_eq!(current["value"]["revision"], total);
        let notices = title_notices(&mut client, &sid).await;
        let revisions: Vec<u64> = notices
            .iter()
            .map(|data| data["titleRevision"].as_u64().unwrap())
            .collect();
        assert_eq!(revisions, (1..=total).collect::<Vec<_>>());
        let last = &current["value"]["title"]["text"];
        assert_eq!(notices.last().unwrap()["title"], *last);
        assert_eq!(
            listed_everywhere(&mut client, &sid).await,
            notices[notices.len() - 1]
        );
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_writes_announce_nothing_and_dropped_calls_still_settle() {
    for _ in 0..3 {
        let store = Store::new();
        let (server, _, metadata) = serve_titles(&store).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let sid = session(&mut client).await;
        attach(&mut client, &sid).await;
        let before = title("Before", "auto");
        assert_eq!(
            metadata.set(&sid, 0, before.clone()).await,
            ok(json!({"revision": 1}))
        );

        store
            .connection()
            .execute_batch(
                "CREATE TRIGGER fail_title_insert BEFORE INSERT ON session_metadata \
                 BEGIN SELECT RAISE(ABORT, 'injected title failure'); END; \
                 CREATE TRIGGER fail_title_update BEFORE UPDATE ON session_metadata \
                 BEGIN SELECT RAISE(ABORT, 'injected title failure'); END",
            )
            .unwrap();
        let failed = metadata.set(&sid, 1, title("Lost", "manual")).await;
        assert_eq!(code(&failed), "storage");
        let native = server
            .service::<dim_app_server::storage::SessionStore>()
            .unwrap();
        let native_error = native
            .set_title(
                &sid,
                1,
                Some(dim_app_server::storage::Title {
                    text: "Lost".into(),
                    source: dim_app_server::storage::TitleSource::Manual,
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(failed["error"]["message"], native_error.to_string());
        assert!(
            failed["error"]["message"]
                .as_str()
                .unwrap()
                .contains("injected title failure"),
            "{failed}"
        );
        assert_eq!(
            metadata.read(&sid).await,
            ok(json!({"revision": 1, "title": before}))
        );
        store
            .connection()
            .execute_batch("DROP TRIGGER fail_title_insert; DROP TRIGGER fail_title_update")
            .unwrap();

        let mut held = hold_title_write(&sid);
        let reply = metadata
            .start("setTitle", set_request(&sid, 1, title("Dropped", "manual")))
            .unwrap();
        let (polled, awaiting) = tokio::sync::oneshot::channel();
        let waiting = tokio::spawn(async move {
            let mut reply = std::pin::pin!(envelope(reply));
            assert!(reply.as_mut().now_or_never().is_none());
            polled.send(()).unwrap();
            reply.await
        });
        held.arrived().await;
        awaiting.await.unwrap();
        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());
        drop(held);
        let settled = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let read = metadata.read(&sid).await;
                if read["value"]["revision"] == 2 {
                    break read;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the dropped write settles");
        assert_eq!(
            settled,
            ok(json!({"revision": 2, "title": title("Dropped", "manual")}))
        );
        assert_eq!(
            title_notices(&mut client, &sid).await,
            vec![
                fields(Some(("Before", "auto")), 1),
                fields(Some(("Dropped", "manual")), 2),
            ]
        );
        let mut native_write = hold_title_write(&sid);
        let reply = native.set_title(
            &sid,
            2,
            Some(dim_app_server::storage::Title {
                text: "Unpolled".into(),
                source: dim_app_server::storage::TitleSource::Manual,
            }),
        );
        tokio::time::timeout(Duration::from_secs(10), native_write.arrived())
            .await
            .expect("set_title admits its write before the returned wait is polled");
        drop(reply);
        drop(native_write);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if native.metadata(&sid).await.unwrap().revision == 3 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("an unpolled native wait cannot defer or cancel its admitted write");
        assert_eq!(
            metadata.read(&sid).await,
            ok(serde_json::to_value(native.metadata(&sid).await.unwrap()).unwrap())
        );
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_settles_admitted_title_writes_and_refuses_later_ones() {
    for _ in 0..3 {
        let store = Store::new();
        let (server, agent, metadata) = serve_titles(&store).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let sid = session(&mut client).await;
        drop((client, agent));

        let mut held = hold_title_write(&sid);
        let running = metadata.spawn("setTitle", set_request(&sid, 0, title("Running", "auto")));
        held.arrived().await;
        let waiting = metadata.spawn("setTitle", set_request(&sid, 1, title("Waiting", "manual")));
        server.shutdown();
        let stopped = tokio::spawn(server.join());

        let missing = || set_request("missing", 0, title("Probe", "auto"));
        let mut probes = vec![];
        tokio::time::timeout(FLOW_GUARD, async {
            while !probes.iter().any(tokio::task::JoinHandle::is_finished) {
                probes.push(metadata.spawn("setTitle", missing()));
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("SessionStore refuses calls once it is closing");
        let late = tokio::time::timeout(FLOW_GUARD, metadata.set(&sid, 2, title("Late", "manual")))
            .await
            .expect("a call after closing starts fails at once");
        assert!(
            refused_while_closing(code(&late), late["error"]["message"].as_str().unwrap()),
            "{late}"
        );
        assert!(!running.is_finished() && !waiting.is_finished());
        assert!(!stopped.is_finished(), "shutdown waits for admitted writes");

        drop(held);
        assert_eq!(running.await.unwrap(), ok(json!({"revision": 1})));
        assert_eq!(waiting.await.unwrap(), ok(json!({"revision": 2})));
        let mut refusals = vec![];
        for probe in probes {
            let reply = probe.await.unwrap();
            refusals.push((
                code(&reply).to_owned(),
                reply["error"]["message"].as_str().unwrap().to_owned(),
            ));
        }
        let admitted = refusals
            .iter()
            .take_while(|(code, _)| code == "not_found")
            .count();
        assert!(admitted < refusals.len(), "{refusals:?}");
        assert!(
            refusals[admitted..]
                .iter()
                .all(|(code, message)| refused_while_closing(code, message)),
            "every probe after closing starts is refused by the closing store or the gone provider: {refusals:?}"
        );
        stopped.await.unwrap().unwrap();

        let (server, agent, metadata) = serve_titles(&store).await;
        let mut client = Client::new_version(&server, false, 3).await;
        session(&mut client).await;
        assert_eq!(
            metadata.read(&sid).await,
            ok(json!({"revision": 2, "title": title("Waiting", "manual")}))
        );
        drop((client, agent));
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn titles_survive_restart_skip_forks_and_go_with_their_session() {
    let store = Store::new();
    let (server, agent, metadata) = serve_titles(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = session(&mut client).await;
    turn(&mut client, &sid, "first").await;
    let kept = title("Kept", "manual");
    assert_eq!(
        metadata.set(&sid, 0, kept.clone()).await,
        ok(json!({"revision": 1}))
    );

    let at = agent.get_session(&sid).unwrap().sequence("main").unwrap();
    let fork = client
        .rpc("session.fork", json!({"sessionId": sid, "at": at}))
        .await;
    assert_ok(&fork);
    let fid = fork["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(
        metadata.read(&fid).await,
        ok(json!({"revision": 0, "title": null}))
    );
    assert_eq!(listed_everywhere(&mut client, &fid).await, fields(None, 0));
    assert_eq!(
        listed_everywhere(&mut client, &sid).await,
        fields(Some(("Kept", "manual")), 1)
    );
    drop((client, agent));
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent, metadata) = serve_titles(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_eq!(
        listed_everywhere(&mut client, &sid).await,
        fields(Some(("Kept", "manual")), 1)
    );
    session(&mut client).await;
    assert_eq!(
        metadata.read(&sid).await,
        ok(json!({"revision": 1, "title": kept}))
    );
    assert_eq!(
        metadata.set(&sid, 1, title("Unloaded", "auto")).await,
        ok(json!({"revision": 2}))
    );
    assert!(agent.get_session(&sid).is_none());
    assert_eq!(
        listed_everywhere(&mut client, &sid).await,
        fields(Some(("Unloaded", "auto")), 2)
    );

    assert_eq!(
        client
            .rpc("session.delete", json!({"sessionId": sid}))
            .await["result"],
        json!({"deleted": true})
    );
    assert!(store.rows(&sid).is_empty(), "{:?}", store.rows(&sid));
    assert_eq!(code(&metadata.read(&sid).await), "not_found");
    assert_eq!(
        code(&metadata.set(&sid, 2, title("Gone", "manual")).await),
        "not_found"
    );
    assert_eq!(listed_everywhere(&mut client, &fid).await, fields(None, 0));
    drop((client, agent));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_typescript_row_reads_and_sets_the_title_through_store() {
    let store = Store::new();
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let rows = SessionTypeScriptConfig {
        python: None,
        acquire: None,
        node: std::env::var_os("DIM_TEST_NODE")
            .expect("DIM_TEST_NODE")
            .into(),
        js_runtime: std::env::var_os("DIM_TEST_JS_RUNTIME")
            .expect("DIM_TEST_JS_RUNTIME")
            .into(),
        anchor: root.join("runtime/package.json"),
        rows: vec![json!({
            "id": "titles",
            "name": root.join("runtime/fixtures/session-metadata.ts"),
            "provides": {},
            "config": {},
        })],
    };
    let row = rows.rows[0].clone();
    let (server, _) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            session_typescript: Some(rows),
            ..store.config()
        },
        |builder| {
            builder.require_part("SessionTitleFixture");
        },
    )
    .await;
    super::session_typescript::plugin_active(&server, &row).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = session(&mut client).await;
    attach(&mut client, &sid).await;
    let call = async |client: &mut Client, method: &str, params: Value| {
        let mut params = params;
        params["sessionId"] = json!(sid);
        let reply = client
            .rpc(&format!("session.titles.{method}"), params)
            .await;
        assert_ok(&reply);
        reply["result"].clone()
    };
    assert_eq!(
        call(&mut client, "read", json!({})).await,
        ok(json!({"revision": 0, "title": null}))
    );
    let native = server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap();
    assert_eq!(
        call(&mut client, "read", json!({})).await,
        ok(serde_json::to_value(native.metadata(&sid).await.unwrap()).unwrap())
    );
    let typed = title("From TypeScript", "manual");
    assert_eq!(
        call(
            &mut client,
            "set",
            json!({"expectedRevision": 0, "title": typed})
        )
        .await,
        ok(json!({"revision": 1}))
    );
    assert_eq!(
        code(
            &call(
                &mut client,
                "set",
                json!({"expectedRevision": 0, "title": null})
            )
            .await
        ),
        "conflict"
    );
    assert_eq!(
        call(&mut client, "read", json!({})).await,
        ok(json!({"revision": 1, "title": typed}))
    );
    assert_eq!(
        title_notices(&mut client, &sid).await,
        vec![fields(Some(("From TypeScript", "manual")), 1)]
    );
    assert_eq!(
        listed_everywhere(&mut client, &sid).await,
        fields(Some(("From TypeScript", "manual")), 1)
    );
    assert_eq!(
        native
            .set_title(
                &sid,
                1,
                Some(dim_app_server::storage::Title {
                    text: "From Rust".into(),
                    source: dim_app_server::storage::TitleSource::Manual,
                })
            )
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        call(&mut client, "read", json!({})).await,
        ok(serde_json::to_value(native.metadata(&sid).await.unwrap()).unwrap())
    );
    assert_eq!(
        title_notices(&mut client, &sid).await,
        vec![fields(Some(("From Rust", "manual")), 2)]
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_attach_converges_when_title_changes_during_attach() {
    let store = Store::new();
    let (server, _, metadata) = serve_titles(&store).await;
    let mut second = Client::new_version(&server, true, 3).await;
    let sid = session(&mut second).await;
    attach(&mut second, &sid).await;

    let mut first = Client::new_version(&server, false, 3).await;
    let hold = server
        .hold_next_attach_registration()
        .expect("the ConnectionHub exists");
    let pending = first
        .send("session.attach", json!({"sessionId": sid}))
        .await;
    tokio::time::timeout(FLOW_GUARD, hold.entered.notified())
        .await
        .expect("attach pauses after reading session_record and before listener registration");
    assert_eq!(
        metadata.set(&sid, 0, title("First auto", "auto")).await,
        ok(json!({"revision": 1}))
    );
    assert_eq!(
        title_notices(&mut second, &sid).await,
        vec![fields(Some(("First auto", "auto")), 1)]
    );
    hold.release.notify_one();
    let reply = first.response(pending).await;
    assert_ok(&reply);
    let notices = title_notices(&mut first, &sid).await;
    assert_eq!(
        title_fields(&reply["result"]),
        fields(Some(("First auto", "auto")), 1)
    );
    assert_eq!(
        converged_title(&reply, &notices),
        fields(Some(("First auto", "auto")), 1)
    );

    let mut reattaching = Client::new_version(&server, false, 3).await;
    let hold = server
        .hold_next_attach_registration()
        .expect("the ConnectionHub exists");
    let pending = reattaching
        .send("session.attach", json!({"sessionId": sid}))
        .await;
    tokio::time::timeout(FLOW_GUARD, hold.entered.notified())
        .await
        .expect("attach pauses before listener registration for manual rename");
    assert_eq!(
        metadata
            .set(&sid, 1, title("Manual rename", "manual"))
            .await,
        ok(json!({"revision": 2}))
    );
    assert_eq!(
        title_notices(&mut second, &sid).await,
        vec![fields(Some(("Manual rename", "manual")), 2)]
    );
    hold.release.notify_one();
    let reply = reattaching.response(pending).await;
    assert_ok(&reply);
    let notices = title_notices(&mut reattaching, &sid).await;
    assert_eq!(
        title_fields(&reply["result"]),
        fields(Some(("Manual rename", "manual")), 2)
    );
    assert_eq!(
        converged_title(&reply, &notices),
        fields(Some(("Manual rename", "manual")), 2)
    );

    let mut publishing = Client::new_version(&server, false, 3).await;
    let hold = server
        .hold_next_attach_publish()
        .expect("the ConnectionHub exists");
    let pending = publishing
        .send("session.attach", json!({"sessionId": sid}))
        .await;
    tokio::time::timeout(FLOW_GUARD, hold.entered.notified())
        .await
        .expect("attach pauses after title read and before sending reply");
    assert_eq!(
        metadata
            .set(&sid, 2, title("Renamed before reply", "manual"))
            .await,
        ok(json!({"revision": 3}))
    );
    assert_eq!(
        title_notices(&mut second, &sid).await,
        vec![fields(Some(("Renamed before reply", "manual")), 3)]
    );
    hold.release.notify_one();
    let reply = publishing.response(pending).await;
    assert_ok(&reply);
    assert!(
        !publishing
            .notices
            .iter()
            .any(|notice| notice["method"] == "session.notice"),
        "buffered title notices must follow the attach reply: {:?}",
        publishing.notices
    );
    assert_eq!(
        title_fields(&reply["result"]),
        fields(Some(("Manual rename", "manual")), 2)
    );
    let notices = title_notices(&mut publishing, &sid).await;
    assert_eq!(
        notices,
        vec![fields(Some(("Renamed before reply", "manual")), 3)]
    );
    assert_eq!(
        converged_title(&reply, &notices),
        fields(Some(("Renamed before reply", "manual")), 3)
    );

    let mut replaying = Client::new_version(&server, false, 3).await;
    let hold = server
        .hold_next_attach_replay()
        .expect("the ConnectionHub exists");
    let pending = replaying
        .send("session.attach", json!({"sessionId": sid}))
        .await;
    let reply = replaying.response(pending).await;
    assert_ok(&reply);
    tokio::time::timeout(FLOW_GUARD, hold.entered.notified())
        .await
        .expect("attach pauses after sending reply and before releasing buffered notices");
    assert_eq!(
        metadata
            .set(&sid, 3, title("Renamed before flush", "manual"))
            .await,
        ok(json!({"revision": 4}))
    );
    assert_eq!(
        title_notices(&mut second, &sid).await,
        vec![fields(Some(("Renamed before flush", "manual")), 4)]
    );
    hold.release.notify_one();
    assert_eq!(
        title_fields(&reply["result"]),
        fields(Some(("Renamed before reply", "manual")), 3)
    );
    let notices = title_notices(&mut replaying, &sid).await;
    assert_eq!(
        notices,
        vec![fields(Some(("Renamed before flush", "manual")), 4)]
    );
    assert_eq!(
        converged_title(&reply, &notices),
        fields(Some(("Renamed before flush", "manual")), 4)
    );

    drop((first, reattaching, publishing, replaying, second));
    server.shutdown();
    server.join().await.unwrap();
}
