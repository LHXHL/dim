use super::*;
use axum::{Json, Router, extract::State, routing::post};
use rusqlite::OpenFlags;
use std::{path::Path, process::Stdio, sync::Mutex};

const PROVIDER_ID: &str = "018ec73f-0000-7000-8000-000000000005";
const MODEL_ID: &str = "fixture";
const CATALOG_WINDOW: u64 = 200_000;
const PROFILE_WINDOW: u64 = 128_000;

#[derive(Default)]
struct Fixture {
    requests: Mutex<Vec<Value>>,
}

async fn completion(State(fixture): State<Arc<Fixture>>, Json(body): Json<Value>) -> String {
    fixture.requests.lock().unwrap().push(body);
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"id":"fixture","choices":[{"index":0,"delta":{"content":"adopted"},"finish_reason":"stop"}]})
    )
}

struct Server {
    child: tokio::process::Child,
    socket: std::path::PathBuf,
}

async fn launch(directory: &Path, profile: &[&str]) -> Server {
    let socket = directory.join("ipc/server.sock");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--unix",
            socket.to_str().unwrap(),
            "--no-ws",
            "--home",
            directory.join("state").to_str().unwrap(),
        ])
        .args(profile)
        .env("HOME", directory)
        .current_dir(directory)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).await.unwrap();
    assert!(!line.is_empty(), "server startup failed");
    Server { child, socket }
}

async fn connect(server: &Server) -> Client {
    let mut client = Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(&server.socket).await.unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    assert_ok(
        &client
            .rpc("hello", json!({"protocolVersion":3,"clientKind":"other"}))
            .await,
    );
    client
}

async fn run_turn(client: &mut Client, session: &Value) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":"main","text":"hello"}),
            )
            .await,
    );
    let mut replied = false;
    loop {
        let event = client.notice("session.event").await["params"]["event"].clone();
        if event["data"]["delta"] == "adopted" {
            replied = true;
        }
        if event["type"] == "turn" && event["name"] == "end" {
            break;
        }
    }
    assert!(replied, "the turn received the model reply");
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session,"branchId":"main"}),
            )
            .await,
    );
}

async fn shutdown(mut server: Server) {
    let mut client = connect(&server).await;
    assert_ok(&client.rpc("daemon.shutdown", json!({"force":false})).await);
    assert!(server.child.wait().await.unwrap().success());
    drop(client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_without_a_capability_snapshot_adopts_the_catalog_entry() {
    tokio::time::timeout(Duration::from_secs(240), async {
        let fixture = Arc::new(Fixture::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/chat/completions", post(completion))
            .with_state(fixture.clone());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let directory = std::path::PathBuf::from("/tmp")
            .join(format!("dim-adoption-{}", uuid::Uuid::new_v4().simple()));
        let home = directory.join("home");
        std::fs::create_dir_all(&home).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let work = directory.join("work");
        std::fs::create_dir_all(&work).unwrap();

        let product = launch(&directory, &["--product-home", home.to_str().unwrap()]).await;
        let mut client = connect(&product).await;
        let capabilities = dim_agent_types::CatalogCapabilities::with_limits(CATALOG_WINDOW, 8_192);
        assert_ok(
            &client
                .rpc(
                    "provider.create",
                    json!({
                        "providerId":PROVIDER_ID,
                        "displayName":"Fixture",
                        "connection":{
                            "driverKind":"openai-compatible",
                            "baseUrl":format!("http://{endpoint}/v1"),
                            "auth":{"type":"anonymous"}
                        },
                        "models":[{
                            "modelId":MODEL_ID,
                            "displayName":MODEL_ID,
                            "status":"active",
                            "capabilities":capabilities
                        }],
                        "enabled":true
                    }),
                )
                .await,
        );
        assert_ok(
            &client
                .rpc(
                    "provider.select",
                    json!({"providerId":PROVIDER_ID,"modelId":MODEL_ID}),
                )
                .await,
        );
        drop(client);
        shutdown(product).await;

        let configuration = directory.join("models.json");
        std::fs::write(
            &configuration,
            json!({
                "defaultModel":{"providerId":PROVIDER_ID,"modelId":MODEL_ID},
                "providers":[{
                    "id":PROVIDER_ID,
                    "kind":"openai-compatible",
                    "baseUrl":format!("http://{endpoint}/v1"),
                    "models":[{
                        "id":MODEL_ID,
                        "contextWindow":PROFILE_WINDOW,
                        "maxOutputTokens":4_096,
                        "config":{"maxTokens":4_096}
                    }]
                }]
            })
            .to_string(),
        )
        .unwrap();
        let configured = launch(
            &directory,
            &["--model-config", configuration.to_str().unwrap()],
        )
        .await;
        let mut client = connect(&configured).await;
        let created = client
            .rpc("session.create", json!({"cwd":work}))
            .await;
        assert_ok(&created);
        let session = created["result"]["sessionId"].clone();
        let attached = client
            .rpc("session.attach", json!({"sessionId":session}))
            .await;
        assert_ok(&attached);
        assert!(
            attached["result"]["capabilitySnapshot"].is_null(),
            "the configured profile stores no snapshot: {attached}"
        );
        let before = fixture.requests.lock().unwrap().len();
        run_turn(&mut client, &session).await;
        assert!(
            fixture.requests.lock().unwrap().len() > before,
            "the configured profile runs a turn"
        );
        drop(client);
        shutdown(configured).await;

        let product = launch(&directory, &["--product-home", home.to_str().unwrap()]).await;
        let mut client = connect(&product).await;
        let attached = client
            .rpc("session.attach", json!({"sessionId":session}))
            .await;
        assert_ok(&attached);
        assert_eq!(
            attached["result"]["capabilitySnapshot"]["capabilities"]["contextWindow"],
            CATALOG_WINDOW,
            "attach adopts the running catalog entry: {attached}"
        );
        let before = fixture.requests.lock().unwrap().len();
        run_turn(&mut client, &session).await;
        assert!(
            fixture.requests.lock().unwrap().len() > before,
            "the adopted Session runs a turn"
        );
        drop(client);
        shutdown(product).await;

        let db = rusqlite::Connection::open_with_flags(
            directory.join("state/dimcode.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let config: String = db
            .query_row(
                "SELECT config FROM agent_sessions WHERE session_id=?1",
                [session.as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        let config: Value = serde_json::from_str(&config).unwrap();
        assert!(
            config["model"]["capabilitySnapshot"].is_null(),
            "the stored Session configuration keeps no snapshot: {config}"
        );
        let configured: String = db
            .query_row(
                "SELECT body FROM timeline_events WHERE session_id=?1 AND kind='context/configured' ORDER BY rowid DESC LIMIT 1",
                [session.as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        let configured: Value = serde_json::from_str(&configured).unwrap();
        assert!(
            configured["record"]["event"]["data"]["settings"]["capabilitySnapshot"].is_null(),
            "the adopted configuration is not written back: {configured}"
        );
        http.abort();
        std::fs::remove_dir_all(directory).unwrap();
    })
    .await
    .expect("the capability adoption flow");
}
