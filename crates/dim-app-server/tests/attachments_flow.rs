use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    defaults,
    defaults::adapters::{EchoModel, MockTools},
    file_storage::FileStoragePlugin,
    host::{HostFuture, ModelConnection, ModelDriver, ModelStream, SessionFiles},
    methods::{RpcError, SessionMethods},
    workspace_tools::{self, WorkspaceToolsConfig},
};
use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionConfig, testing::MinimalHost};
use dim_agent_runtime::{SessionLines, TimelineStore, testing::chain_events};
use dim_agent_types::EventKind;
use dim_app_server::{
    RunningServer, ServerConfig, serve,
    storage::{ReadGapGuard, SessionStore, SessionStorePlugin, SqliteStoragePlugin},
};
use rusqlite::Connection;
use rutis::host::CtxHost;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::Notify,
};
use tokio_util::sync::CancellationToken;

const MIB: usize = 1024 * 1024;

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let directory = PathBuf::from("/tmp").join(format!("dim-att-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(directory.join("work")).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(directory.canonicalize().unwrap())
    }
    fn database(&self) -> PathBuf {
        self.0.join("dimcode.sqlite")
    }
    fn files(&self) -> PathBuf {
        self.0.join("dimcode.sqlite.session-files")
    }
    fn entries(&self) -> Vec<String> {
        let mut entries: Vec<String> = match std::fs::read_dir(self.files()) {
            Ok(entries) => entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| !name.starts_with(".dim-file-storage-"))
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(error) => panic!("{error}"),
        };
        entries.sort();
        entries
    }
    fn owned(&self, session: &str) -> i64 {
        Connection::open(self.database())
            .unwrap()
            .query_row(
                "SELECT count(*) FROM session_file_owners WHERE session_id = ?1",
                [session],
                |row| row.get(0),
            )
            .unwrap()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn launch(home: &Home, native: bool) -> RunningServer {
    launch_with_model(home, native, Arc::new(EchoModel), None).await
}

async fn launch_with_model(
    home: &Home,
    native: bool,
    model: Arc<dyn ModelDriver>,
    session_postgres_url_file: Option<PathBuf>,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts_with_model(&mut builder, Default::default(), model);
    let mut config = ServerConfig {
        unix_path: Some(home.0.join("server.sock")),
        websocket_address: None,
        session_postgres_url_file,
        ..Default::default()
    };
    if native {
        workspace_tools::install(
            &mut builder,
            WorkspaceToolsConfig {
                boundary: None,
                output_root: home.0.join("command-output"),
            },
        );
        let model = json!({"id":"scripted","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":64}});
        let models = AimuxModels::from_config(
            serde_json::from_value::<ModelConfigFile>(json!({
                "defaultModel": {"providerId": "local", "modelId": "scripted"},
                "providers": [
                    {"id": "local", "kind": "openai-compatible", "baseUrl": "http://127.0.0.1:1/v1", "models": [model]},
                    {"id": "restricted", "kind": "openai-compatible", "apiKeyEnv": "DIM_TEST_MISSING_IMAGE_CREDENTIAL", "compatible": {"preset": "xai"}, "baseUrl": "http://127.0.0.1:1/v1", "models": [model]}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        config.target_home = Some(home.0.clone());
        config.model_catalog = Some(Arc::new(models));
    } else {
        defaults::tool_host(&mut builder, Arc::new(MockTools));
    }
    serve(builder, config).await.unwrap()
}

struct Client {
    stream: BufReader<UnixStream>,
    id: u64,
}
impl Client {
    async fn connect(server: &RunningServer) -> Self {
        Self::version(server, 3).await
    }
    async fn open(server: &RunningServer) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .unwrap();
        Self {
            stream: BufReader::new(stream),
            id: 0,
        }
    }
    async fn version(server: &RunningServer, version: u32) -> Self {
        let mut client = Self::open(server).await;
        let hello = client
            .rpc(
                "hello",
                json!({"protocolVersion": version, "clientKind": "other"}),
            )
            .await;
        assert_eq!(hello["result"]["protocolVersion"], version, "{hello}");
        client
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let request = json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
        let stream = self.stream.get_mut();
        stream
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let mut line = String::new();
                assert_ne!(self.stream.read_line(&mut line).await.unwrap(), 0);
                let value: Value = serde_json::from_str(&line).unwrap();
                if value["id"] == self.id {
                    return value;
                }
            }
        })
        .await
        .expect("response deadline")
    }
    async fn create(&mut self, cwd: &std::path::Path) -> String {
        let created = self
            .rpc("session.create", json!({"cwd": cwd, "tools": ["read"]}))
            .await;
        created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned()
    }
}

fn failure(reply: &Value) -> (i64, &str) {
    (
        reply["error"]["code"]
            .as_i64()
            .unwrap_or_else(|| panic!("{reply}")),
        reply["error"]["data"]["appError"]
            .as_str()
            .unwrap_or_default(),
    )
}

struct HeldModel {
    entered: tokio::sync::Notify,
    release: CancellationToken,
}

impl ModelDriver for HeldModel {
    fn invoke(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            self.entered.notify_one();
            tokio::select! { _ = self.release.cancelled() => (), _ = cancel.cancelled() => () }
            EchoModel.invoke(request, connection, cancel).await
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_upload_steer_preserves_original_files_and_checks_explicit_replacements() {
    let home = Home::new();
    let model = Arc::new(HeldModel {
        entered: Default::default(),
        release: CancellationToken::new(),
    });
    let server = launch_with_model(&home, true, model.clone(), None).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let other = client.create(&home.0.join("work")).await;
    let base = json!({"sessionId":session,"branchId":"main"});
    let put = client
        .rpc("attachment.put", json!({"sessionId": session,"text":"abc"}))
        .await;
    let file = &put["result"]["attachmentId"];
    let upload =
        json!({"type":"attachment","fileId":file,"name":"paste.txt","bytes":3,"text":"[paste]"});
    let foreign = client
        .rpc("attachment.put", json!({"sessionId":other,"text":"def"}))
        .await;
    let mut foreign_upload = upload.clone();
    foreign_upload["fileId"] = foreign["result"]["attachmentId"].clone();
    let started = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"hold turn"}),
        )
        .await;
    assert!(started.get("error").is_none(), "{started}");
    tokio::time::timeout(Duration::from_secs(10), model.entered.notified())
        .await
        .unwrap();
    for action in [
        "original live",
        "original reconnect",
        "explicit upload",
        "edited text",
    ] {
        let queued = client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"user":{"content":[upload]}}),
            )
            .await;
        let original = &queued["result"]["event"];
        assert!(original["id"].is_string(), "{queued}");
        if action == "original reconnect" {
            drop(client);
            client = Client::version(&server, 4).await;
            let attached = client
                .rpc("session.attach", json!({"sessionId":session}))
                .await;
            assert!(attached.get("error").is_none(), "{attached}");
        }
        let pending = client.rpc("session.input.pending", base.clone()).await;
        let held = pending["result"]["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["inputId"] == original["id"])
            .unwrap();
        assert_eq!(held["user"]["content"][0]["type"], "text");
        let mut withdraw = base.clone();
        withdraw["inputId"] = held["inputId"].clone();
        let mut bad = withdraw.clone();
        bad["steer"] = json!({"content":[foreign_upload]});
        let before = client.rpc("session.sources", base.clone()).await;
        let rejected = client.rpc("session.input.withdraw", bad.clone()).await;
        assert!(rejected.get("error").is_some(), "{rejected}");
        bad["steerSequence"] = held["sequence"].clone();
        assert!(
            client
                .rpc("session.input.withdraw", bad)
                .await
                .get("error")
                .is_some()
        );
        let mut wrong = withdraw.clone();
        wrong["steerSequence"] = started["result"]["event"]["sequence"].clone();
        assert!(
            client
                .rpc("session.input.withdraw", wrong)
                .await
                .get("error")
                .is_some()
        );
        let after = client.rpc("session.sources", base.clone()).await;
        assert_eq!(before["result"]["items"], after["result"]["items"]);
        let remaining = client.rpc("session.input.pending", base.clone()).await;
        assert!(
            remaining["result"]["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["inputId"] == original["id"] && item["applied"] == false)
        );
        match action {
            "explicit upload" => withdraw["steer"] = json!({"content":[upload]}),
            "edited text" => withdraw["steer"] = held["user"].clone(),
            _ => withdraw["steerSequence"] = held["sequence"].clone(),
        }
        let accepted = client.rpc("session.input.withdraw", withdraw).await;
        assert_eq!(accepted["result"]["status"], "deleted", "{accepted}");
        let adopted = &accepted["result"]["steer"]["inputId"];
        assert!(adopted.is_string());
        assert_ne!(adopted, &original["id"]);
        let sources = client.rpc("session.sources", base.clone()).await;
        let found = sources["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| &item["eventId"] == adopted);
        if action == "edited text" {
            assert!(found.is_none());
        } else {
            assert_eq!(&found.unwrap()["fileId"], file);
        }
    }
    for _ in 0..18 {
        let queued = client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"text":"queued text"}),
            )
            .await;
        assert!(queued.get("error").is_none(), "{queued}");
    }
    let mut page = client.rpc("session.sources", base.clone()).await;
    assert_eq!(page["result"]["items"], json!([]));
    let mut recovered = Vec::new();
    while page["result"]["done"] == false {
        let mut next = base.clone();
        next["after"] = page["result"]["next"].clone();
        page = client.rpc("session.sources", next).await;
        recovered.extend(
            page["result"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["fileId"].clone()),
        );
    }
    assert_eq!(recovered, vec![file.clone(); 7]);
    model.release.cancel();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_stores_a_session_file_the_model_reads_without_approval() {
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::connect(&server).await;
    let sid = client.create(&home.0.join("work")).await;
    let methods = client
        .rpc("session.methods", json!({"sessionId": sid}))
        .await;
    assert!(
        methods["result"]["methods"]
            .as_array()
            .unwrap()
            .contains(&json!({"name": "attachment.put", "mutating": true})),
        "{methods}"
    );

    let text = "first line\nsecond line: naïve café ✓\n";
    let reply = client
        .rpc("attachment.put", json!({"sessionId": sid, "text": text}))
        .await;
    let id = reply["result"]["attachmentId"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
        .to_owned();
    let path = home.files().join(&id).join("paste.txt");
    assert_eq!(
        reply["result"],
        json!({"attachmentId": id, "path": path, "bytes": text.len()})
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": sid, "branchId": "main", "text": format!("tool:read {}", json!({"path": path}))}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    let history = chain_events(
        &server.agent().unwrap().get_session(&sid).unwrap(),
        "main",
        ..,
    )
    .await
    .unwrap();
    assert!(
        !history
            .iter()
            .any(|event| matches!(event.kind, EventKind::ApprovalRequest(_)))
    );
    let results: Vec<_> = history
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data.results.clone()),
            _ => None,
        })
        .flatten()
        .map(|call| call.result)
        .collect();
    assert_eq!(results.len(), 1, "{results:?}");
    assert_ne!(results[0].is_error, Some(true), "{:?}", results[0]);
    assert!(
        serde_json::to_string(&results[0].content)
            .unwrap()
            .contains("second line: naïve café ✓"),
        "{:?}",
        results[0]
    );

    let again = client
        .rpc("attachment.put", json!({"sessionId": sid, "text": text}))
        .await;
    let again_id = again["result"]["attachmentId"]
        .as_str()
        .unwrap_or_else(|| panic!("{again}"));
    assert_ne!(again_id, id);
    assert_eq!(
        again["result"]["path"],
        json!(home.files().join(again_id).join("paste.txt"))
    );
    let named = client
        .rpc(
            "attachment.put",
            json!({"sessionId": sid, "name": "notes.md", "text": "# notes"}),
        )
        .await;
    let named_id = named["result"]["attachmentId"].as_str().unwrap();
    assert_eq!(
        named["result"]["path"],
        json!(home.files().join(named_id).join("notes.md"))
    );
    assert_eq!(home.owned(&sid), 3);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_sources_pages_reopened_uploads_and_tool_images() {
    check_reopened_sources(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_session_sources_pages_reopened_uploads_and_tool_images() {
    let url = std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
    check_reopened_sources(Some(url.into())).await;
}

async fn check_reopened_sources(postgres_url_file: Option<PathBuf>) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use dim_agent_types::native_files::{READY, UPLOAD};
    let home = Home::new();
    let start = || launch_with_model(&home, true, Arc::new(EchoModel), postgres_url_file.clone());
    let server = start().await;
    let mut client = Client::version(&server, 4).await;
    let work = home.0.join("work");
    let created = client.rpc("session.create", json!({"cwd":work,"tools":["read","branch"],"permissionPolicy":{"allowedTools":["read","branch"]}})).await;
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let other = client.create(&work).await;
    let mut observer = Client::version(&server, 4).await;
    let methods = observer
        .rpc("session.methods", json!({"sessionId":session}))
        .await;
    assert!(
        methods["result"]["methods"]
            .as_array()
            .unwrap()
            .contains(&json!({"name":"session.sources","mutating":false})),
        "{methods}"
    );
    let attached = observer
        .rpc("session.attach", json!({"sessionId":session}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let mut upload = Client::version(&server, 4).await;
    let bytes = b"ordinary file\0bytes";
    let header = json!({"jsonrpc":"2.0", "id":2,"method":UPLOAD,"params":{"sessionId":session,"name":"notes.bin","byteLength":bytes.len(),"image":false}});
    upload
        .stream
        .get_mut()
        .write_all(format!("{header}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    upload.stream.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["method"],
        READY,
        "{line}"
    );
    upload.stream.get_mut().write_all(bytes).await.unwrap();
    line.clear();
    upload.stream.read_line(&mut line).await.unwrap();
    let receipt: Value = serde_json::from_str::<Value>(&line).unwrap()["result"].take();
    drop(upload);
    let reference = json!({"type":"attachment","text":format!("[notes.bin]({})",receipt["path"].as_str().unwrap()),"fileId":receipt["attachmentId"],"name":"notes.bin","bytes":bytes.len()});
    let image_bytes = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg==").unwrap();
    let path = work.join("image.png");
    std::fs::write(&path, &image_bytes).unwrap();
    let image = client
        .rpc(
            "attachment.import",
            json!({"sessionId":session,"path":path,"image":true}),
        )
        .await["result"]["image"]
        .take();
    let block = json!({"type":"image","source":image});
    let input = json!({"sessionId":session,"user":{"content":[reference,{"type":"text","text":reference["text"]},block,block]}});
    let submitted = client.rpc("session.submit", input).await;
    let input_id = submitted["result"]["event"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{submitted}"));
    let display = json!({"type":"text","text":reference["text"]});
    assert_eq!(
        submitted["result"]["event"]["data"]["user"]["content"][0],
        display
    );
    let live = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let mut line = String::new();
            assert_ne!(observer.stream.read_line(&mut line).await.unwrap(), 0);
            let notice: Value = serde_json::from_str(&line).unwrap();
            let event = &notice["params"]["event"];
            if event["id"] == input_id {
                break event.clone();
            }
        }
    })
    .await
    .expect("v4 subscription received the adopted input");
    assert_eq!(live["data"]["user"]["content"][0], display);
    assert!(
        client
            .rpc(
                "session.submit",
                json!({"sessionId":other,"user":{"content":[reference]}})
            )
            .await
            .get("error")
            .is_some()
    );
    let generate = json!({"sessionId":session,"text":format!("tool:read {}",json!({"path":path}))});
    let idle = json!({"sessionId":session,"branchId":"main"});
    assert!(
        client
            .rpc("session.idle", idle.clone())
            .await
            .get("error")
            .is_none()
    );
    assert!(
        client
            .rpc("session.submit", generate.clone())
            .await
            .get("error")
            .is_none()
    );
    assert!(
        client
            .rpc("session.idle", idle.clone())
            .await
            .get("error")
            .is_none()
    );
    drop(client);
    let mut client = Client::version(&server, 4).await;
    let attached = client
        .rpc("session.attach", json!({"sessionId":session}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let history = observer
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":"main","limit":256}),
        )
        .await;
    let historical = history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["id"] == input_id)
        .unwrap();
    assert_eq!(historical["data"]["user"]["content"][0], display);
    assert_eq!(
        uuid::Uuid::parse_str(input_id).unwrap().get_version_num(),
        7
    );
    drop(observer);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let server = start().await;
    let mut client = Client::version(&server, 4).await;
    let mut page = client
        .rpc(
            "session.sources",
            json!({"sessionId":session,"branchId":"main","limit":1}),
        )
        .await["result"]
        .take();
    let cutoff = page["through"].clone();
    let initial_cursor = page["next"].clone();
    assert!(initial_cursor.is_string(), "{page}");
    drop(client);
    let mut client = Client::version(&server, 4).await;
    assert!(
        client
            .rpc(
                "session.sources",
                json!({"sessionId":other,"branchId":"main","after":initial_cursor})
            )
            .await
            .get("error")
            .is_some()
    );
    assert!(
        client
            .rpc("session.submit", generate)
            .await
            .get("error")
            .is_none()
    );
    assert!(
        client
            .rpc("session.idle", idle)
            .await
            .get("error")
            .is_none()
    );
    let mut uploads = Vec::new();
    let mut generated = Vec::new();
    loop {
        assert_eq!(page["through"], cutoff);
        let items = page["items"].as_array().unwrap();
        assert!(items.len() <= 1);
        for item in items {
            let mut params = item["read"].clone();
            let method = params.as_object_mut().unwrap().remove("method").unwrap();
            let read = client.rpc(method.as_str().unwrap(), params.clone()).await;
            let read_bytes = STANDARD
                .decode(read["result"]["data"].as_str().unwrap())
                .unwrap();
            if item["kind"] == "user_attachment" {
                assert_eq!(item["eventId"], input_id);
                uploads.push((item["ordinal"].as_u64().unwrap(), item["fileId"].clone()));
                if item["fileId"] == receipt["attachmentId"] {
                    assert_eq!(item["name"], "notes.bin");
                    assert_eq!(read_bytes, bytes);
                } else {
                    assert_eq!(read_bytes, image_bytes);
                }
            } else {
                assert_eq!(item["kind"], "generated_media");
                assert!(item["callId"].is_string());
                assert_eq!(read_bytes, image_bytes);
                generated.push(item["eventId"].clone());
            }
            params["sessionId"] = json!(other);
            assert!(
                client
                    .rpc(method.as_str().unwrap(), params)
                    .await
                    .get("error")
                    .is_some()
            );
        }
        if page["done"] == true {
            break;
        }
        page = client
            .rpc(
                "session.sources",
                json!({"sessionId":session,"branchId":"main","limit":1,"after":page["next"]}),
            )
            .await["result"]
            .take();
    }
    uploads.sort_by_key(|item| item.0);
    assert_eq!(
        uploads,
        vec![
            (0, receipt["attachmentId"].clone()),
            (2, image["fileId"].clone()),
            (3, image["fileId"].clone())
        ]
    );
    assert_eq!(generated.len(), 1);
    let latest = client
        .rpc(
            "session.sources",
            json!({"sessionId":session,"branchId":"main"}),
        )
        .await;
    assert!(
        latest["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "generated_media" && item["eventId"] != generated[0])
    );
    let created = client.rpc("session.branch_create", json!({"sessionId":session,"parentBranchId":"main","at":latest["result"]["through"],"prompt":"inspect uploaded files"})).await;
    let child = &created["result"]["branch"]["branchId"];
    assert!(child.is_string(), "{created}");
    let branch = json!({"sessionId":session,"branchId":child});
    let adopted = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"branchId":child,"user":{"content":[reference]}}),
        )
        .await;
    assert!(adopted.get("error").is_none(), "{adopted}");
    assert!(
        client
            .rpc("session.idle", branch.clone())
            .await
            .get("error")
            .is_none()
    );
    let ended = client.rpc("session.branch_end", branch.clone()).await;
    assert!(ended.get("error").is_none(), "{ended}");
    let archived = client.rpc("session.sources", branch).await;
    let children = archived["result"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{archived}"));
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["fileId"], receipt["attachmentId"]);
    assert_eq!(children[0]["eventId"], adopted["result"]["event"]["id"]);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachment_put_rejects_bad_requests_and_reports_store_failures() {
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::connect(&server).await;
    let sid = client.create(&home.0.join("work")).await;

    std::fs::write(home.files(), b"not a directory").unwrap();
    let reply = client
        .rpc("attachment.put", json!({"sessionId": sid, "text": "x"}))
        .await;
    assert_eq!(failure(&reply), (-32000, "storage_failed"));
    assert_eq!(home.owned(&sid), 0);
    std::fs::remove_file(home.files()).unwrap();
    let retried = client
        .rpc("attachment.put", json!({"sessionId": sid, "text": "x"}))
        .await;
    assert!(retried.get("error").is_none(), "{retried}");

    let entries = home.entries();
    for params in [
        json!({"sessionId": sid}),
        json!({"sessionId": sid, "text": 5}),
        json!({"sessionId": sid, "text": "x", "name": 7}),
        json!({"sessionId": sid, "text": "x", "lines": 1}),
    ] {
        let reply = client.rpc("attachment.put", params.clone()).await;
        assert_eq!(failure(&reply), (-32602, "invalid_params"), "{params}");
    }
    let empty = client
        .rpc("attachment.put", json!({"sessionId": sid, "text": ""}))
        .await;
    assert_eq!(failure(&empty), (-32000, "attachment_invalid"));
    for name in ["../x", ".hidden", "AUTH.JSON"] {
        let reply = client
            .rpc(
                "attachment.put",
                json!({"sessionId": sid, "name": name, "text": "x"}),
            )
            .await;
        assert_eq!(failure(&reply), (-32000, "attachment_invalid"), "{name}");
    }
    let over = client
        .rpc(
            "attachment.put",
            json!({"sessionId": sid, "text": "a".repeat(10 * MIB + 1)}),
        )
        .await;
    assert_eq!(failure(&over), (-32000, "attachment_too_large"));
    assert_eq!(home.entries(), entries);
    assert_eq!(home.owned(&sid), 1);

    let limit = client
        .rpc(
            "attachment.put",
            json!({"sessionId": sid, "text": "a".repeat(10 * MIB)}),
        )
        .await;
    assert_eq!(limit["result"]["bytes"], 10 * MIB, "{}", limit["error"]);

    let closed = client.rpc("session.close", json!({"sessionId": sid})).await;
    assert!(closed.get("error").is_none(), "{closed}");
    let reply = client
        .rpc("attachment.put", json!({"sessionId": sid, "text": "x"}))
        .await;
    assert_eq!(failure(&reply), (-32000, "session_closed"));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bound_connection_without_an_authorizer_cannot_upload_to_a_readable_session() {
    use dim_agent_types::native_files::{READY, UPLOAD};
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let hello = json!({
        "protocolVersion":4, "clientKind":"other", "features":["session.submit.authorization"],
        "submissionAuthorization":{"providerId":"absent","claims":{}}
    });
    let mut restricted = Client::open(&server).await;
    let handshake = restricted.rpc("hello", hello.clone()).await;
    let features = handshake["result"]["features"].as_array().unwrap();
    assert!(features.contains(&json!("session.history")));
    assert!(!features.contains(&json!("session.submit.authorization")));
    let header = json!({"sessionId":session,"name":"test.txt","byteLength":1,"image":false});
    let request = json!({"jsonrpc":"2.0","id":2,"method":UPLOAD,"params":header});
    let wire = format!("{request}\n");
    restricted
        .stream
        .get_mut()
        .write_all(wire.as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    restricted.stream.read_line(&mut line).await.unwrap();
    let refused: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        refused["id"], 2,
        "upload must be refused before ready: {refused}"
    );
    assert_eq!(failure(&refused), (-32601, "unknown_method"));
    assert!(!features.contains(&json!(UPLOAD)));
    for name in [
        "session.create",
        "session.create.worktree",
        "session.submit",
        "session.fork",
        "session.delete",
        "approval.respond",
        "session.stop",
        "session.stop.turnId",
        "session.stop.submissionId",
        "session.branch_create",
        "session.branch_end",
        "session.branch_set_default",
        "session.model.update",
        "session.permission.update",
        "provider.refresh",
    ] {
        assert!(
            !features.contains(&json!(name)),
            "{name} advertised on a read-only connection"
        );
    }

    let mut reader = Client::open(&server).await;
    reader.rpc("hello", hello).await;
    let history = reader
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":"main","limit":10}),
        )
        .await;
    assert!(history["result"].is_object(), "{history}");
    let inventory = reader
        .rpc("session.methods", json!({"sessionId":session}))
        .await;
    assert!(
        inventory["result"]["methods"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["mutating"] == false),
        "{inventory}"
    );
    let target = json!({"sessionId":session,"branchId":"main"});
    for (method, params) in [
        ("session.create", json!({"cwd":home.0.join("work")})),
        (
            "session.create",
            json!({"cwd":home.0.join("work"),"worktree":{}}),
        ),
        (
            "session.stop",
            json!({"sessionId":session,"submissionId":uuid::Uuid::new_v4().to_string()}),
        ),
        ("session.stop", target.clone()),
        (
            "session.stop",
            json!({"sessionId":session,"branchId":"main","turnId":"absent"}),
        ),
        ("session.branch_end", target.clone()),
        ("session.delete", json!({"sessionId":session})),
        (
            "approval.respond",
            json!({"sessionId":session,"branchId":"main","requestId":"r","decision":"allow"}),
        ),
        (
            "session.input.update",
            json!({"sessionId":session,"branchId":"main","inputId":"i","user":{"content":[{"type":"text","text":"replacement"}]}}),
        ),
        (
            "session.input.withdraw",
            json!({"sessionId":session,"branchId":"main","inputId":"i"}),
        ),
        (
            "session.question.respond",
            json!({"sessionId":session,"branchId":"main","requestId":"r","callId":"c","declined":true}),
        ),
        ("provider.refresh", json!({"providerId":"absent"})),
        ("daemon.shutdown", json!({})),
    ] {
        let denied = reader.rpc(method, params).await;
        assert_eq!(
            failure(&denied),
            (-32601, "unknown_method"),
            "{method}: {denied}"
        );
    }
    let path = home.0.join("work/test.txt");
    std::fs::write(&path, "x").unwrap();
    for (method, params) in [
        (
            "attachment.import",
            json!({"sessionId":session,"path":path,"image":false}),
        ),
        ("attachment.put", json!({"sessionId":session,"text":"x"})),
    ] {
        let denied = reader.rpc(method, params).await;
        assert_eq!(failure(&denied), (-32601, "unknown_method"), "{denied}");
    }
    assert_eq!(home.owned(&session), 0);
    assert!(home.entries().is_empty());

    let mut ordinary = Client::version(&server, 4).await;
    ordinary
        .stream
        .get_mut()
        .write_all(wire.as_bytes())
        .await
        .unwrap();
    line.clear();
    ordinary.stream.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["method"],
        READY
    );
    ordinary.stream.get_mut().write_all(b"x").await.unwrap();
    line.clear();
    ordinary.stream.read_line(&mut line).await.unwrap();
    assert!(
        serde_json::from_str::<Value>(&line).unwrap()["result"]["attachmentId"].is_string(),
        "{line}"
    );
    assert_eq!(home.owned(&session), 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_without_native_storage_answers_unknown_method() {
    let home = Home::new();
    let server = launch(&home, false).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    let sid = created["result"]["sessionId"].as_str().unwrap();
    let reply = client
        .rpc("attachment.put", json!({"sessionId": sid, "text": "x"}))
        .await;
    assert_eq!(failure(&reply), (-32601, "unknown_method"));
    let methods = client
        .rpc("session.methods", json!({"sessionId":sid}))
        .await;
    assert!(
        methods["result"]["methods"]
            .as_array()
            .unwrap()
            .iter()
            .all(|method| method["name"] != "session.sources")
    );
    let sources = client
        .rpc(
            "session.sources",
            json!({"sessionId":sid,"branchId":"main"}),
        )
        .await;
    assert_eq!(failure(&sources), (-32601, "unknown_method"));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

struct Contract {
    root: rutis::Ctx,
    store: Arc<SessionStore>,
    agent: MinimalHost,
}
impl Contract {
    async fn mount(home: &Home, file_storage: bool) -> Self {
        let root = rutis::Ctx::root().unwrap();
        if file_storage {
            (&root.plugin(FileStoragePlugin::new(vec![home.0.clone()])))
                .await
                .unwrap();
        }
        (&root.plugin(SqliteStoragePlugin::new(home.database())))
            .await
            .unwrap();
        let catalog = dim_app_server::catalog();
        let build = rutis_loader::resolve::Build::default();
        let names = dim_agent_runtime::Names::copy(&catalog, &build);
        (&root.plugin(SessionStorePlugin::new(&names, 0).unwrap()))
            .await
            .unwrap();
        let store = root.get::<SessionStore>().unwrap();
        let mut builder = AgentBuilder::new(AgentConfig::default());
        builder.timeline_store(store.timeline_store());
        defaults::install(&mut builder);
        defaults::mock_hosts(&mut builder);
        dim_agent_attachments::install(&mut builder);
        builder.process_value(root.get::<SessionFiles>().unwrap());
        let agent = MinimalHost::start(&builder).await.unwrap();
        Self { root, store, agent }
    }
    async fn session(&self) -> (String, Arc<SessionMethods>) {
        let session = self
            .agent
            .create_session(SessionConfig::default(), Default::default())
            .await
            .unwrap();
        let methods = session.session_service::<SessionMethods>().unwrap();
        (session.id().to_owned(), methods)
    }
    async fn close(self) {
        self.agent.close().await.unwrap();
        self.root.shutdown().await.unwrap();
    }
}
async fn put(
    methods: &SessionMethods,
    session: &str,
    stopping: CancellationToken,
) -> Result<Value, RpcError> {
    SessionMethods::call(
        methods,
        "attachment.put".into(),
        json!({"sessionId": session, "text": "pasted"}),
        None,
        stopping,
        |_| {},
    )
    .unwrap()
    .reply
    .await
    .unwrap()
}
fn rejected(reply: Result<Value, RpcError>) -> (i32, String) {
    let error = reply.expect_err("the put was rejected");
    (error.code, error.data.unwrap().app_error)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unload_during_a_put_answers_service_reloading_and_stores_nothing() {
    let home = Home::new();
    let contract = Contract::mount(&home, true).await;
    let (sid, methods) = contract.session().await;
    let unloading = CancellationToken::new();
    unloading.cancel();
    let interrupted = SessionMethods::call(
        &methods,
        "session.sources".into(),
        json!({"sessionId":sid,"branchId":"main"}),
        None,
        unloading.clone(),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        rejected(interrupted.reply.await.unwrap()),
        (-32000, "operation_interrupted".into())
    );
    let _ = interrupted.settled.await;
    assert_eq!(
        rejected(put(&methods, &sid, unloading).await),
        (-32000, "service_reloading".into())
    );
    assert_eq!(home.owned(&sid), 0);
    assert_eq!(home.entries(), Vec::<String>::new());
    let retried = put(&methods, &sid, CancellationToken::new()).await.unwrap();
    assert!(retried["attachmentId"].is_string(), "{retried}");
    assert_eq!(home.owned(&sid), 1);
    contract.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_record_gone_before_the_commit_answers_session_closed() {
    let home = Home::new();
    let contract = Contract::mount(&home, true).await;
    let (sid, methods) = contract.session().await;
    contract
        .store
        .timeline_store()
        .rollback_session(&sid)
        .await
        .unwrap();
    assert_eq!(
        rejected(put(&methods, &sid, CancellationToken::new()).await),
        (-32000, "session_closed".into())
    );
    assert_eq!(home.owned(&sid), 0);
    assert_eq!(home.entries(), Vec::<String>::new());
    let _ = contract.agent.close().await;
    contract.root.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_inactive_node_storage_answers_node_unavailable() {
    let home = Home::new();
    let contract = Contract::mount(&home, false).await;
    let (sid, methods) = contract.session().await;
    assert_eq!(
        rejected(put(&methods, &sid, CancellationToken::new()).await),
        (-32000, "node_unavailable".into())
    );
    assert_eq!(home.owned(&sid), 0);
    assert!(!home.files().exists());
    assert!(
        contract
            .agent
            .get_session(&sid)
            .unwrap()
            .session_service::<SessionMethods>()
            .is_ok_and(|methods| methods.listed().iter().any(|m| m.name == "attachment.put"))
    );
    contract.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_image_is_a_session_reference_and_reads_are_scoped() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::connect(&server).await;
    let session = client.create(&home.0.join("work")).await;
    let other = client.create(&home.0.join("work")).await;
    let bytes = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg==").unwrap();
    let source = home.0.join("input.png");
    std::fs::write(&source, &bytes).unwrap();
    let imported = client
        .rpc(
            "attachment.import",
            json!({"sessionId":session,"path":source,"image":true}),
        )
        .await;
    assert!(imported.get("error").is_none(), "{imported}");
    let image = &imported["result"]["image"];
    assert_eq!(image["type"], "file");
    assert_eq!(image["mediaType"], "image/png");
    assert!(image.get("data").is_none());
    std::fs::remove_file(source).unwrap();
    let read = client
        .rpc(
            "attachment.read",
            json!({"sessionId":session,"fileId":image["fileId"],"offset":0}),
        )
        .await;
    assert_eq!(
        STANDARD
            .decode(read["result"]["data"].as_str().unwrap())
            .unwrap(),
        bytes
    );
    let foreign = client
        .rpc(
            "attachment.read",
            json!({"sessionId":other,"fileId":image["fileId"],"offset":0}),
        )
        .await;
    assert_eq!(
        foreign["error"]["code"], -32000,
        "a foreign file keeps the ownership code: {foreign}"
    );
    assert_eq!(
        foreign["error"]["data"]["appError"], "session_closed",
        "a foreign file keeps the ownership application code: {foreign}"
    );
    assert!(
        client
            .rpc(
                "session.submit",
                json!({"sessionId":other,"user":{"content":[{"type":"image","source":image}]}})
            )
            .await
            .get("error")
            .is_some()
    );
    let active = server.agent().unwrap().get_session(&session).unwrap();
    let mut selected = active.config().model.clone();
    let mut capabilities = dim_agent_types::ModelCapabilities::with_limits(128000, 4096);
    capabilities.vision = true;
    capabilities.input_limits = Some(dim_agent_types::ModelInputLimits {
        max_images: std::num::NonZeroU32::new(1),
        ..Default::default()
    });
    selected.capability_snapshot = Some(dim_agent_types::ModelCapabilitySnapshot {
        target: dim_agent_types::ModelId {
            provider_id: selected.provider_id.clone(),
            model_id: selected.model_id.clone(),
        },
        capabilities,
        reasoning: None,
        service_tier: None,
    });
    active
        .line("main")
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(selected.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    active.idle("main").await.unwrap();
    let gif_path = home.0.join("input.gif");
    let gif_bytes = STANDARD
        .decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7")
        .unwrap();
    std::fs::write(&gif_path, gif_bytes).unwrap();
    let gif_import = client
        .rpc(
            "attachment.import",
            json!({"sessionId":session,"path":gif_path,"image":true}),
        )
        .await;
    let gif = &gif_import["result"]["image"];
    assert_eq!(gif["mediaType"], "image/gif", "{gif_import}");
    let gif_block = json!({"type":"image","source":gif});
    for provider in ["local", "restricted"] {
        selected.provider_id = provider.into();
        selected.model_id = "scripted".into();
        let target = &mut selected.capability_snapshot.as_mut().unwrap().target;
        target.provider_id = provider.into();
        target.model_id = "scripted".into();
        active
            .line("main")
            .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
            .unwrap()
            .configure(dim_agent_capabilities::prompt::PromptConfigure {
                model: Some(selected.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        active.idle("main").await.unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let reply = client.rpc("session.submit",json!({"sessionId":session,"submissionId":id,"user":{"content":[gif_block,gif_block]}})).await;
        if provider == "local" {
            assert!(
                reply["error"]["message"]
                    .as_str()
                    .is_some_and(|s| s.contains("at most 1")),
                "{reply}"
            );
            assert!(!chain_events(&active, "main", ..).await.unwrap().iter().any(|event| matches!(&event.kind, EventKind::InputMessage(data) if data.submission_id.as_ref()==Some(&id))));
        } else {
            assert!(reply["result"]["event"].is_object(), "{reply}");
            active.idle("main").await.unwrap();
        }
    }
    let batch_id = uuid::Uuid::new_v4().to_string();
    let next_id = uuid::Uuid::new_v4().to_string();
    let block = json!({"type":"image","source":image});
    let rejected = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"submissionId":batch_id,"user":{"content":[block,block]}}),
        )
        .await;
    assert!(
        rejected["error"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("at most 1")),
        "{rejected}"
    );
    assert!(!chain_events(&active, "main", ..).await.unwrap().iter().any(|event| matches!(&event.kind, EventKind::InputMessage(data) if data.submission_id.as_deref() == Some(batch_id.as_str()))));
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"submissionId":batch_id,"user":{"content":[block]}}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    active.idle("main").await.unwrap();
    selected
        .capability_snapshot
        .as_mut()
        .unwrap()
        .capabilities
        .input_limits = Some(dim_agent_types::ModelInputLimits {
        max_request_bytes: std::num::NonZeroU32::new(64),
        ..Default::default()
    });
    active
        .line("main")
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(selected),
            ..Default::default()
        })
        .await
        .unwrap();
    active.idle("main").await.unwrap();
    let retry = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"submissionId":batch_id,"user":{"content":[block]}}),
        )
        .await;
    assert_eq!(retry["result"], submitted["result"]);
    let rejected = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"submissionId":next_id,"user":{"content":[block]}}),
        )
        .await;
    assert!(
        rejected["error"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("64-byte")),
        "{rejected}"
    );
    let text = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"submissionId":next_id,"text":"continue"}),
        )
        .await;
    assert!(text.get("error").is_none(), "{text}");
    active.idle("main").await.unwrap();
    retry_during_publication(&server, &mut client, &session, json!({"content":[block]})).await;
    server.shutdown();
}

async fn retry_during_publication(
    server: &RunningServer,
    client: &mut Client,
    session: &str,
    user: Value,
) {
    let held_id = uuid::Uuid::new_v4().to_string();
    let mut publication = dim_app_server::storage::timeline_testing::hold_publication(
        session,
        "main",
        "input/message",
    );
    let context = server
        .agent()
        .unwrap()
        .routed_session(session)
        .unwrap()
        .line("main")
        .unwrap()
        .context();
    let accepted = context
        .input(dim_agent_types::InputMessageData {
            submission_id: Some(held_id.clone()),
            user: Some(serde_json::from_value(user.clone()).unwrap()),
            ..Default::default()
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), publication.arrived())
        .await
        .unwrap();
    let duplicate = json!({"sessionId":session,"submissionId":held_id,"user":user});
    {
        let retry = client.rpc("session.submit", duplicate.clone());
        tokio::pin!(retry);
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut retry)
                .await
                .is_err()
        );
        let (reply, reload) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(&mut retry, server.restart("Rpc"))
        })
        .await
        .expect("Rpc unload releases the duplicate before publication");
        reload.unwrap();
        assert_eq!(failure(&reply).1, "submission_unknown", "{reply}");
    }
    publication.release();
    let recovered = client.rpc("session.submit", duplicate).await;
    assert_eq!(
        recovered["result"]["event"]["sequence"], accepted.event.sequence,
        "{recovered}"
    );
    let active = server.agent().unwrap().get_session(session).unwrap();
    let events = chain_events(&active, "main", ..).await.unwrap();
    let matching = events.iter().filter(|event| {
        matches!(&event.kind, EventKind::InputMessage(input)
            if input.submission_id.as_deref() == Some(&held_id))
    });
    assert_eq!(
        matching.count(),
        1,
        "a retry returns the one committed input"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restored_selections_use_the_stored_protocol_for_image_admission() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    async fn product(home: &Home) -> RunningServer {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::install_local_execution(
            &mut builder,
            dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
            WorkspaceToolsConfig {
                boundary: None,
                output_root: home.0.join("outputs"),
            },
            Default::default(),
        );
        dim_app_server::permissions::rules::install(&mut builder);
        defaults::mock_model_hosts(&mut builder);
        dim_modality::install(&mut builder);
        serve(
            builder,
            ServerConfig {
                product_home: Some(home.0.clone()),
                target_home: Some(home.0.clone()),
                unix_path: Some(home.0.join("server.sock")),
                websocket_address: None,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }
    let home = Home::new();
    let gif = home.0.join("work/input.gif");
    std::fs::write(
        &gif,
        STANDARD
            .decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7")
            .unwrap(),
    )
    .unwrap();
    let server = product(&home).await;
    let mut client = Client::connect(&server).await;
    let mut cases = Vec::new();
    for driver in ["gemini", "openai-compatible"] {
        let provider = uuid::Uuid::new_v4().to_string();
        let cwd = home.0.join("work").join(driver);
        std::fs::create_dir(&cwd).unwrap();
        let input_path = cwd.join("input.gif");
        std::fs::copy(&gif, &input_path).unwrap();
        let mut caps = dim_agent_types::CatalogCapabilities::with_limits(16000, 200);
        caps.vision = true;
        caps.input_limits = Some(dim_agent_types::ModelInputLimits {
            max_images: std::num::NonZeroU32::new(1),
            ..Default::default()
        });
        let created = client.rpc("provider.create",json!({"providerId":provider,"displayName":driver,"connection":{"driverKind":driver,"baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"bearer"},"credential":{"action":"set","value":"fixture-token"}},"models":[{"modelId":"image-model","displayName":"image model","status":"active","capabilities":caps}],"enabled":true})).await;
        assert!(created.get("error").is_none(), "{created}");
        let selected = client
            .rpc(
                "provider.select",
                json!({"providerId":provider,"modelId":"image-model","cwd":cwd}),
            )
            .await;
        assert!(selected.get("error").is_none(), "{selected}");
        let session = client.create(&cwd).await;
        let active = server.agent().unwrap().get_session(&session).unwrap();
        let mut model = active.config().model.clone();
        assert_eq!(model.provider_id, provider);
        model.metadata = None;
        active
            .line("main")
            .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
            .unwrap()
            .configure(dim_agent_capabilities::prompt::PromptConfigure {
                model: Some(model),
                ..Default::default()
            })
            .await
            .unwrap();
        active.idle("main").await.unwrap();
        let imported = client
            .rpc(
                "attachment.import",
                json!({"sessionId":session,"path":input_path,"image":true}),
            )
            .await;
        assert_eq!(
            imported["result"]["image"]["mediaType"], "image/gif",
            "{imported}"
        );
        let disconnected = client.rpc("provider.update",json!({"providerId":provider, "expectedVersion":created["result"]["version"],"patch":{"credential":{"action":"clear"},"enabled":false}})).await;
        assert!(
            disconnected.get("error").is_none(),
            "{disconnected} {created}"
        );
        cases.push((
            driver,
            session,
            json!({"type":"image","source":imported["result"]["image"]}),
        ));
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let server = product(&home).await;
    let mut client = Client::connect(&server).await;
    for (driver, session, image) in cases {
        let attached = client
            .rpc("session.attach", json!({"sessionId":session}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");
        let active = server.agent().unwrap().get_session(&session).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let user = json!({"content":[image,image]});
        let reply = client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"submissionId":id,"user":user}),
            )
            .await;
        if driver == "gemini" {
            assert!(reply["result"]["event"].is_object(), "{reply}");
            active.idle("main").await.unwrap();
            retry_during_publication(&server, &mut client, &session, user).await;
        } else {
            assert!(
                reply["error"]["message"]
                    .as_str()
                    .is_some_and(|s| s.contains("at most 1")),
                "{reply}"
            );
        }
        let recorded = chain_events(&active, "main", ..).await.unwrap();
        assert_eq!(recorded.iter().any(|event| matches!(&event.kind, EventKind::InputMessage(data) if data.submission_id.as_ref()==Some(&id))), driver=="gemini");
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_input_update_validates_and_replaces_attachments() {
    let home = Home::new();
    let cwd = home.0.join("work");
    let model = Arc::new(HeldModel {
        entered: Default::default(),
        release: CancellationToken::new(),
    });
    let server = launch_with_model(&home, true, model.clone(), None).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&cwd).await;
    let other = client.create(&cwd).await;
    let base = json!({"sessionId": session, "branchId": "main"});

    let first_put = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session, "name": "first.txt", "text": "first payload"}),
        )
        .await;
    let first_file = first_put["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let second_put = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session, "name": "second.txt", "text": "second payload"}),
        )
        .await;
    let second_file = second_put["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let foreign_put = client
        .rpc(
            "attachment.put",
            json!({"sessionId": other, "name": "foreign.txt", "text": "foreign payload"}),
        )
        .await;
    let foreign_file = foreign_put["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();

    let started = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "text": "hold turn"}),
        )
        .await;
    assert!(started.get("error").is_none(), "{started}");
    tokio::time::timeout(Duration::from_secs(10), model.entered.notified())
        .await
        .unwrap();

    let first_block = json!({
        "type": "attachment",
        "text": "[first.txt]",
        "fileId": first_file,
        "name": "first.txt",
        "mediaType": "text/plain",
        "bytes": 13
    });
    let second_block = json!({
        "type": "attachment",
        "text": "[second.txt]",
        "fileId": second_file,
        "name": "second.txt",
        "mediaType": "text/plain",
        "bytes": 14
    });
    let foreign_block = json!({
        "type": "attachment",
        "text": "[foreign.txt]",
        "fileId": foreign_file,
        "name": "foreign.txt",
        "mediaType": "text/plain",
        "bytes": 15
    });

    let queued_a = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "user": {"content": [{"type": "text", "text": "A old"}, first_block]}}),
        )
        .await;
    let id_a = queued_a["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let queued_b = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "user": {"content": [{"type": "text", "text": "B keep"}, second_block]}}),
        )
        .await;
    let id_b = queued_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let rejected = client
        .rpc(
            "session.input.update",
            json!({
                "sessionId": session,
                "branchId": "main",
                "inputId": id_a,
                "user": {"content": [{"type": "text", "text": "bad"}, foreign_block]}
            }),
        )
        .await;
    assert!(rejected.get("error").is_some(), "{rejected}");

    let updated = client
        .rpc(
            "session.input.update",
            json!({
                "sessionId": session,
                "branchId": "main",
                "inputId": id_a,
                "user": {"content": [{"type": "text", "text": "A new"}, second_block]}
            }),
        )
        .await;
    assert_eq!(updated["result"]["status"], "updated", "{updated}");
    let new_id_a = updated["result"]["inputId"].as_str().unwrap().to_owned();

    let pending = client.rpc("session.input.pending", base.clone()).await;
    let held: Vec<_> = pending["result"]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["applied"] == false)
        .collect();
    assert_eq!(held.len(), 2, "{pending}");
    assert_eq!(held[0]["inputId"], new_id_a);
    assert_eq!(held[0]["user"]["content"][0]["text"], "A new");
    assert_eq!(held[1]["user"]["content"][0]["text"], "B keep");
    let new_id_b = held[1]["inputId"].as_str().unwrap().to_owned();
    assert_ne!(new_id_b, id_b);

    let sources = client.rpc("session.sources", base.clone()).await;
    let items = sources["result"]["items"].as_array().unwrap();
    let for_a = items.iter().find(|item| item["eventId"] == new_id_a);
    let for_b = items.iter().find(|item| item["eventId"] == new_id_b);
    assert_eq!(for_a.unwrap()["fileId"], second_file, "{sources}");
    assert_eq!(for_b.unwrap()["fileId"], second_file, "{sources}");

    let png_bytes = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg==",
    )
    .unwrap();
    let png_path = home.0.join("update-image.png");
    std::fs::write(&png_path, &png_bytes).unwrap();
    let imported = client
        .rpc(
            "attachment.import",
            json!({"sessionId": session, "path": png_path, "image": true}),
        )
        .await;
    assert!(imported.get("error").is_none(), "{imported}");
    let session_image = json!({"type": "image", "source": imported["result"]["image"]});
    let foreign_imported = client
        .rpc(
            "attachment.import",
            json!({"sessionId": other, "path": png_path, "image": true}),
        )
        .await;
    assert!(
        foreign_imported.get("error").is_none(),
        "{foreign_imported}"
    );
    let foreign_image = json!({"type": "image", "source": foreign_imported["result"]["image"]});
    let inline_image = json!({
        "type": "image",
        "source": {
            "type": "base64",
            "mediaType": "image/png",
            "data": "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg=="
        }
    });
    let too_many_images: Vec<_> = (0..21).map(|_| session_image.clone()).collect();

    for (label, bad_content) in [
        (
            "inline base64",
            json!([{"type": "text", "text": "inline"}, inline_image]),
        ),
        (
            "foreign image",
            json!([{"type": "text", "text": "foreign"}, foreign_image]),
        ),
        ("more than 20 images", json!(too_many_images)),
    ] {
        let bad = client
            .rpc(
                "session.input.update",
                json!({
                    "sessionId": session,
                    "branchId": "main",
                    "inputId": new_id_a,
                    "user": {"content": bad_content}
                }),
            )
            .await;
        assert!(
            bad.get("error").is_some(),
            "{label} must be rejected: {bad}"
        );
    }

    let with_image = client
        .rpc(
            "session.input.update",
            json!({
                "sessionId": session,
                "branchId": "main",
                "inputId": new_id_a,
                "user": {"content": [{"type": "text", "text": "A with image"}, session_image]}
            }),
        )
        .await;
    assert_eq!(with_image["result"]["status"], "updated", "{with_image}");
    let image_id_a = with_image["result"]["inputId"].as_str().unwrap().to_owned();
    let after_image = client.rpc("session.input.pending", base.clone()).await;
    let held_after: Vec<_> = after_image["result"]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["applied"] == false)
        .collect();
    assert_eq!(held_after.len(), 2, "{after_image}");
    assert_eq!(held_after[0]["inputId"], image_id_a);
    assert_eq!(held_after[0]["user"]["content"][1]["type"], "image");

    model.release.cancel();
    let active = server.agent().unwrap().get_session(&session).unwrap();
    active.idle("main").await.unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

struct RecordingModel {
    recorded: Arc<Mutex<Vec<Arc<dim_agent_types::ModelRequest>>>>,
    notify: Notify,
}

impl ModelDriver for RecordingModel {
    fn invoke(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let recorded = self.recorded.clone();
        Box::pin(async move {
            recorded.lock().unwrap().push(request.clone());
            self.notify.notify_one();
            EchoModel.invoke(request, connection, cancel).await
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_stored_image_is_skipped_by_sources_and_omitted_in_later_requests() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use dim_agent_types::{MessageContent, MessagePart};
    let home = Home::new();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(RecordingModel {
        recorded: recorded.clone(),
        notify: Notify::new(),
    });
    let server = launch_with_model(&home, true, model.clone(), None).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let base = json!({"sessionId":session,"branchId":"main"});
    let put = client
        .rpc("attachment.put", json!({"sessionId": session,"text":"abc"}))
        .await;
    let paste = json!({"type":"attachment","fileId":put["result"]["attachmentId"],"name":"paste.txt","bytes":3,"text":"[paste]"});
    let path = home.0.join("image.png");
    std::fs::write(
        &path,
        STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg==")
            .unwrap(),
    )
    .unwrap();
    let imported = client
        .rpc(
            "attachment.import",
            json!({"sessionId":session,"path":path,"image":true}),
        )
        .await;
    assert!(imported.get("error").is_none(), "{imported}");
    let image = imported["result"]["image"].clone();
    let file_id = image["fileId"].as_str().unwrap().to_owned();
    let block = json!({"type":"image","source":image});
    let first = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"user":{"content":[paste,{"type":"text","text":"first turn"},block]}}),
        )
        .await;
    assert!(first.get("error").is_none(), "{first}");
    tokio::time::timeout(Duration::from_secs(15), model.notify.notified())
        .await
        .expect("the first turn reaches the model");
    let first_request = recorded.lock().unwrap()[0].clone();
    assert!(
        first_request.messages.iter().any(|message| matches!(
            &message.content,
            MessageContent::Parts(parts) if parts.iter().any(|part| matches!(
                part,
                MessagePart::Image { source }
                    if source.data.as_deref().is_some_and(|data| !data.is_empty())
            ))
        )),
        "the intact image is sent as data"
    );

    std::fs::remove_dir_all(home.files().join(&file_id)).unwrap();
    let sources = client.rpc("session.sources", base.clone()).await;
    let items = sources["result"]["items"].as_array().unwrap();
    assert!(
        items.iter().all(|item| item["fileId"] != file_id),
        "sources skip the lost file: {sources}"
    );
    assert!(
        items
            .iter()
            .any(|item| item["fileId"] == put["result"]["attachmentId"]),
        "sources keep the rest: {sources}"
    );
    let read = client
        .rpc(
            "attachment.read",
            json!({"sessionId":session,"fileId":file_id,"offset":0}),
        )
        .await;
    assert_eq!(read["error"]["code"], -32000, "{read}");
    assert_eq!(
        read["error"]["data"]["appError"], "storage_failed",
        "reading the lost file reports storage: {read}"
    );

    let second = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"second turn"}),
        )
        .await;
    assert!(second.get("error").is_none(), "{second}");
    tokio::time::timeout(Duration::from_secs(15), model.notify.notified())
        .await
        .expect("the second turn reaches the model");
    let second_request = recorded.lock().unwrap().last().unwrap().clone();
    assert!(
        second_request.messages.iter().any(|message| matches!(
            &message.content,
            MessageContent::Parts(parts) if parts.iter().any(|part| matches!(
                part,
                MessagePart::Text { text, .. } if text == "[Image omitted: the stored file is missing.]"
            ))
        )),
        "the lost image reaches the model as its placeholder"
    );
    assert!(
        !second_request.messages.iter().any(|message| matches!(
            &message.content,
            MessageContent::Parts(parts) if parts.iter().any(|part| matches!(
                part,
                MessagePart::Image { source } if source.file_id.as_deref() == Some(&file_id)
            ))
        )),
        "no request still references the lost file"
    );
    assert!(
        second_request
            .messages
            .iter()
            .any(|message| match &message.content {
                MessageContent::Text(text) => text == "second turn",
                MessageContent::Parts(parts) => parts.iter().any(|part| matches!(
                    part,
                    MessagePart::Text { text, .. } if text == "second turn"
                )),
            }),
        "the new text reaches the model"
    );
    server.shutdown();
    server.join().await.unwrap();
}

async fn import_image(client: &mut Client, session: &str, home: &Home, name: &str) -> Value {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let path = home.0.join(name);
    std::fs::write(
        &path,
        STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg==")
            .unwrap(),
    )
    .unwrap();
    let imported = client
        .rpc(
            "attachment.import",
            json!({"sessionId":session,"path":path,"image":true}),
        )
        .await;
    assert!(imported.get("error").is_none(), "{imported}");
    imported["result"]["image"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_image_in_the_current_input_is_rejected_naming_it_and_text_afterward_works() {
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let kept = import_image(&mut client, &session, &home, "kept.png").await;
    let lost = import_image(&mut client, &session, &home, "lost.png").await;
    let lost_id = lost["fileId"].as_str().unwrap().to_owned();
    std::fs::remove_dir_all(home.files().join(&lost_id)).unwrap();
    let rejected = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"user":{"content":[{"type":"image","source":kept},{"type":"image","source":lost}]}}),
        )
        .await;
    let error = rejected["error"].clone();
    assert_eq!(error["code"], -32603, "{rejected}");
    assert!(
        error.get("data").is_none(),
        "the admission keeps the base error shape: {rejected}"
    );
    assert!(
        error["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&lost_id),
        "the admission names the lost file: {rejected}"
    );
    let after = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"after"}),
        )
        .await;
    assert!(after.get("error").is_none(), "{after}");
    server.shutdown();
    server.join().await.unwrap();
}

struct HeldRecordingModel {
    entered: Notify,
    release: CancellationToken,
    recorded: Arc<Mutex<Vec<Arc<dim_agent_types::ModelRequest>>>>,
    notify: Notify,
}

impl ModelDriver for HeldRecordingModel {
    fn invoke(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let recorded = self.recorded.clone();
        Box::pin(async move {
            self.entered.notify_one();
            tokio::select! {
                _ = self.release.cancelled() => {}
                _ = cancel.cancelled() => {}
            }
            recorded.lock().unwrap().push(request.clone());
            self.notify.notify_one();
            EchoModel.invoke(request, connection, cancel).await
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admitted_image_lost_while_queued_fails_its_turn_naming_it_and_text_afterward_works() {
    use dim_agent_types::{MessageContent, MessagePart};
    let home = Home::new();
    let model = Arc::new(HeldRecordingModel {
        entered: Notify::new(),
        release: CancellationToken::new(),
        recorded: Arc::new(Mutex::new(Vec::new())),
        notify: Notify::new(),
    });
    let server = launch_with_model(&home, true, model.clone(), None).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let mut observer = Client::version(&server, 4).await;
    let attached = observer
        .rpc("session.attach", json!({"sessionId":session}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let held = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"hold turn"}),
        )
        .await;
    assert!(held.get("error").is_none(), "{held}");
    tokio::time::timeout(Duration::from_secs(10), model.entered.notified())
        .await
        .unwrap();
    let pending = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"pending"}),
        )
        .await;
    let input_id = pending["result"]["event"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{pending}"))
        .to_owned();
    let lost = import_image(&mut client, &session, &home, "lost.png").await;
    let lost_id = lost["fileId"].as_str().unwrap().to_owned();
    std::fs::remove_dir_all(home.files().join(&lost_id)).unwrap();
    let updated = client
        .rpc(
            "session.input.update",
            json!({"sessionId":session,"branchId":"main","inputId":input_id,"user":{"content":[{"type":"image","source":lost}]}}),
        )
        .await;
    let error = updated["error"].clone();
    assert_eq!(error["code"], -32603, "{updated}");
    assert!(
        error.get("data").is_none(),
        "editing a held input keeps the base error shape: {updated}"
    );
    assert!(
        error["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&lost_id),
        "editing a held input names the lost file: {updated}"
    );
    let image = import_image(&mut client, &session, &home, "queued.png").await;
    let file_id = image["fileId"].as_str().unwrap().to_owned();
    let queued = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"user":{"content":[{"type":"image","source":image}]}}),
        )
        .await;
    assert!(queued.get("error").is_none(), "{queued}");
    std::fs::remove_dir_all(home.files().join(&file_id)).unwrap();
    model.release.cancel();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let mut line = String::new();
            assert_ne!(observer.stream.read_line(&mut line).await.unwrap(), 0);
            let notice: Value = serde_json::from_str(&line).unwrap();
            if notice["method"] == "session.event" {
                let event = &notice["params"]["event"];
                if event["type"] == "turn"
                    && event["name"] == "end"
                    && event["data"]["status"] == "failed"
                    && event["data"]["error"]
                        .as_str()
                        .unwrap_or_default()
                        .contains(&file_id)
                {
                    break;
                }
            }
        }
    })
    .await
    .expect("the failed turn names the lost image");
    let after = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"after"}),
        )
        .await;
    assert!(after.get("error").is_none(), "{after}");
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let reached =
                model.recorded.lock().unwrap().iter().any(|request| {
                    request.messages.iter().any(|message| {
                        match &message.content {
                    MessageContent::Text(text) => text == "after",
                    MessageContent::Parts(parts) => parts.iter().any(|part| {
                        matches!(part, MessagePart::Text { text, .. } if text == "after")
                    }),
                }
                    })
                });
            if reached {
                break;
            }
            model.notify.notified().await;
        }
    })
    .await
    .expect("the text turn reaches the driver");
    server.shutdown();
    server.join().await.unwrap();
}

async fn plugin_failure(
    files: &SessionFiles,
    caller: &rutis::Ctx,
    method: &str,
    session: &str,
    file_id: &str,
) -> Value {
    let failure = match method {
        "size" => files
            .size(
                caller,
                dim_agent_capabilities::host::SessionFileRef {
                    session_id: session.into(),
                    file_id: file_id.into(),
                },
            )
            .await
            .unwrap_err(),
        _ => files
            .read(
                caller,
                dim_agent_capabilities::host::ReadSessionFile {
                    session_id: session.into(),
                    file_id: file_id.into(),
                    offset: 0,
                },
            )
            .await
            .unwrap_err(),
    };
    serde_json::to_value(failure).unwrap()
}

fn replace_slot_with_directory(directory: &std::path::Path) {
    let entry = std::fs::read_dir(directory)
        .unwrap()
        .find(|entry| {
            entry
                .as_ref()
                .is_ok_and(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        })
        .expect("the stored file directory has its file entry")
        .unwrap();
    let path = entry.path();
    assert!(
        std::fs::read_dir(&path).is_err(),
        "the entry must be a file: {path:?}"
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_file_entry_at_admission_keeps_the_sanitized_storage_message() {
    let home = Home::new();
    let model = Arc::new(RecordingModel {
        recorded: Arc::new(Mutex::new(Vec::new())),
        notify: Notify::new(),
    });
    let server = launch_with_model(&home, true, model.clone(), None).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let image = import_image(&mut client, &session, &home, "slot.png").await;
    let image_id = image["fileId"].as_str().unwrap().to_owned();
    replace_slot_with_directory(&home.files().join(&image_id));
    for content in [
        json!([{"type":"image","source":image}]),
        json!([{"type":"text","text":"kept"},{"type":"image","source":{"type":"file","fileId":image_id,"mediaType":"image/png"}}]),
    ] {
        let rejected = client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"user":{"content":content}}),
            )
            .await;
        let error = rejected["error"].clone();
        assert_eq!(error["code"], -32603, "{rejected}");
        assert!(
            error.get("data").is_none(),
            "the admission keeps the base error shape: {rejected}"
        );
        assert_eq!(
            error["message"], "Session operation failed",
            "a replaced entry keeps the sanitized message: {rejected}"
        );
    }
    let put = client
        .rpc("attachment.put", json!({"sessionId":session,"text":"abc"}))
        .await;
    let attachment_id = put["result"]["attachmentId"].as_str().unwrap().to_owned();
    replace_slot_with_directory(&home.files().join(&attachment_id));
    let rejected = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"user":{"content":[{"type":"attachment","fileId":attachment_id,"name":"paste.txt","bytes":3,"text":"[paste]"}]}}),
        )
        .await;
    let error = rejected["error"].clone();
    assert_eq!(error["code"], -32603, "{rejected}");
    assert!(error.get("data").is_none(), "{rejected}");
    assert_eq!(
        error["message"], "Session operation failed",
        "a replaced upload entry keeps the sanitized message: {rejected}"
    );
    let after = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"after"}),
        )
        .await;
    assert!(after.get("error").is_none(), "{after}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn editing_and_withdrawing_an_input_keep_the_base_error_shapes_and_name_true_losses() {
    use dim_agent_types::{MessageContent, MessagePart};
    let home = Home::new();
    let model = Arc::new(HeldRecordingModel {
        entered: Notify::new(),
        release: CancellationToken::new(),
        recorded: Arc::new(Mutex::new(Vec::new())),
        notify: Notify::new(),
    });
    let server = launch_with_model(&home, true, model.clone(), None).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let held = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"hold turn"}),
        )
        .await;
    assert!(held.get("error").is_none(), "{held}");
    tokio::time::timeout(Duration::from_secs(10), model.entered.notified())
        .await
        .unwrap();
    let pending = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"pending"}),
        )
        .await;
    let input_id = pending["result"]["event"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{pending}"))
        .to_owned();
    let image = import_image(&mut client, &session, &home, "slot.png").await;
    let image_id = image["fileId"].as_str().unwrap().to_owned();
    replace_slot_with_directory(&home.files().join(&image_id));
    let updated = client
        .rpc(
            "session.input.update",
            json!({"sessionId":session,"branchId":"main","inputId":input_id,"user":{"content":[{"type":"image","source":image}]}}),
        )
        .await;
    let error = updated["error"].clone();
    assert_eq!(error["code"], -32603, "{updated}");
    assert!(error.get("data").is_none(), "{updated}");
    assert_eq!(
        error["message"], "Session operation failed",
        "editing with a replaced entry keeps the sanitized message: {updated}"
    );
    let put = client
        .rpc("attachment.put", json!({"sessionId":session,"text":"abc"}))
        .await;
    let attachment_id = put["result"]["attachmentId"].as_str().unwrap().to_owned();
    std::fs::remove_dir_all(home.files().join(&attachment_id)).unwrap();
    let withdrawn = client
        .rpc(
            "session.input.withdraw",
            json!({"sessionId":session,"branchId":"main","inputId":input_id,"steer":{"content":[{"type":"attachment","fileId":attachment_id,"name":"paste.txt","bytes":3,"text":"[paste]"}]}}),
        )
        .await;
    let error = withdrawn["error"].clone();
    assert_eq!(error["code"], -32603, "{withdrawn}");
    assert!(
        error.get("data").is_none(),
        "withdrawing with a lost upload keeps the base error shape: {withdrawn}"
    );
    assert!(
        error["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&attachment_id),
        "withdrawing with a lost upload names the file: {withdrawn}"
    );
    model.release.cancel();
    let after = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"text":"after"}),
        )
        .await;
    assert!(after.get("error").is_none(), "{after}");
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let reached =
                model.recorded.lock().unwrap().iter().any(|request| {
                    request.messages.iter().any(|message| {
                        match &message.content {
                    MessageContent::Text(text) => text == "after",
                    MessageContent::Parts(parts) => parts.iter().any(|part| {
                        matches!(part, MessagePart::Text { text, .. } if text == "after")
                    }),
                }
                    })
                });
            if reached {
                break;
            }
            model.notify.notified().await;
        }
    })
    .await
    .expect("the text turn reaches the driver");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_lost_between_ownership_and_read_keeps_public_closed_and_plugin_not_found() {
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let read_image = import_image(&mut client, &session, &home, "read.png").await;
    let read_id = read_image["fileId"].as_str().unwrap().to_owned();
    let _gap = ReadGapGuard::unlink(read_id.clone(), home.files().join(&read_id));
    let read = client
        .rpc(
            "attachment.read",
            json!({"sessionId":session,"fileId":read_id,"offset":0}),
        )
        .await;
    assert_eq!(read["error"]["code"], -32000, "{read}");
    assert_eq!(
        read["error"]["data"]["appError"], "session_closed",
        "the late disappearance keeps the public closed answer: {read}"
    );
    let plugin_image = import_image(&mut client, &session, &home, "plugin.png").await;
    let plugin_id = plugin_image["fileId"].as_str().unwrap().to_owned();
    let _gap = ReadGapGuard::unlink(plugin_id.clone(), home.files().join(&plugin_id));
    let files = server.service::<SessionFiles>().unwrap();
    let caller = rutis::Ctx::root().unwrap();
    let failure = files
        .read(
            &caller,
            dim_agent_capabilities::host::ReadSessionFile {
                session_id: session.clone(),
                file_id: plugin_id.clone(),
                offset: 0,
            },
        )
        .await
        .unwrap_err();
    let failure = serde_json::to_value(failure).unwrap();
    assert_eq!(failure["code"], "not_found", "{failure}");
    assert_eq!(failure["message"], "Session file not found", "{failure}");
    let lost_image = import_image(&mut client, &session, &home, "lost.png").await;
    let lost_id = lost_image["fileId"].as_str().unwrap().to_owned();
    let lost_directory = home.files().join(&lost_id);
    std::fs::remove_dir_all(&lost_directory).unwrap();
    let lost_listing = std::fs::read_dir(&lost_directory).unwrap_err().to_string();
    for method in ["size", "read"] {
        let failure = plugin_failure(&files, &caller, method, &session, &lost_id).await;
        assert_eq!(failure["code"], "storage", "{failure}");
        assert_eq!(
            failure["message"], lost_listing,
            "a lost directory keeps the base diagnostic: {failure}"
        );
    }
    for method in ["size", "read"] {
        let failure = plugin_failure(
            &files,
            &caller,
            method,
            &session,
            "01234567-89ab-4cde-8f01-23456789abcd",
        )
        .await;
        assert_eq!(failure["code"], "not_found", "{failure}");
        assert_eq!(failure["message"], "Session file not found", "{failure}");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_faces_keep_the_base_diagnostic_for_a_directory_loss_and_a_file_loss() {
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let files = server.service::<SessionFiles>().unwrap();
    let caller = rutis::Ctx::root().unwrap();
    let directory_loss = import_image(&mut client, &session, &home, "directory.png").await;
    let directory_id = directory_loss["fileId"].as_str().unwrap().to_owned();
    let directory = home.files().join(&directory_id);
    std::fs::remove_dir_all(&directory).unwrap();
    let listing = std::fs::read_dir(&directory).unwrap_err().to_string();
    let read = client
        .rpc(
            "attachment.read",
            json!({"sessionId":session,"fileId":directory_id,"offset":0}),
        )
        .await;
    assert_eq!(read["error"]["code"], -32000, "{read}");
    assert_eq!(
        read["error"]["data"]["appError"], "storage_failed",
        "{read}"
    );
    assert_eq!(
        read["error"]["message"], listing,
        "a lost directory keeps the base diagnostic: {read}"
    );
    for method in ["size", "read"] {
        let failure = plugin_failure(&files, &caller, method, &session, &directory_id).await;
        assert_eq!(failure["code"], "storage", "{failure}");
        assert_eq!(
            failure["message"], listing,
            "a lost directory keeps the base diagnostic: {failure}"
        );
    }
    let file_loss = import_image(&mut client, &session, &home, "file.png").await;
    let file_id = file_loss["fileId"].as_str().unwrap().to_owned();
    let directory = home.files().join(&file_id);
    let entry = std::fs::read_dir(&directory)
        .unwrap()
        .find(|entry| {
            entry
                .as_ref()
                .is_ok_and(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        })
        .expect("the stored file directory has its file entry")
        .unwrap();
    std::fs::remove_file(entry.path()).unwrap();
    let read = client
        .rpc(
            "attachment.read",
            json!({"sessionId":session,"fileId":file_id,"offset":0}),
        )
        .await;
    assert_eq!(read["error"]["code"], -32000, "{read}");
    assert_eq!(
        read["error"]["data"]["appError"], "storage_failed",
        "{read}"
    );
    assert_eq!(
        read["error"]["message"], "Session file is missing",
        "a lost file keeps the base message: {read}"
    );
    for method in ["size", "read"] {
        let failure = plugin_failure(&files, &caller, method, &session, &file_id).await;
        assert_eq!(failure["code"], "storage", "{failure}");
        assert_eq!(
            failure["message"], "Session file is missing",
            "a lost file keeps the base message: {failure}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_image_file_id_keeps_the_base_invalid_id_message_at_submit() {
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::version(&server, 4).await;
    let session = client.create(&home.0.join("work")).await;
    let rejected = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"user":{"content":[{"type":"image","source":{"type":"file","fileId":"","mediaType":"image/png"}}]}}),
        )
        .await;
    let error = rejected["error"].clone();
    assert_eq!(error["code"], -32602, "{rejected}");
    assert_eq!(error["data"]["appError"], "invalid_params", "{rejected}");
    assert_eq!(
        error["message"], "Invalid file id",
        "an empty image file id keeps the base message: {rejected}"
    );
    server.shutdown();
    server.join().await.unwrap();
}
