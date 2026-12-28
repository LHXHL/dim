use super::*;
use axum::{Json, Router, extract::State, routing::post};
use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    context::summary_strategy::ProductSummaryStrategyConfig,
    history::HistoryRenderer,
    host::{IdentityContext, PrepareContextHost},
    model_provider::ModelProviderPlugin,
    prompt::state::PromptSnapshot,
    timeline_tree::BranchToolConfig,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_app_server::provider::{
    ProviderService,
    testing::{cancel_provider_stop, hold_before_startup_retain},
};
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opening_a_stored_session_reports_only_missing_providers_as_profile_mismatches() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let root = directory.path();
    let home = root.join("product");
    let config = root.join("models.json");
    let file_profile = ["--model-config", config.to_str().unwrap()];
    let product = ["--product-home", home.to_str().unwrap()];
    write_config(root, "file-only", MODEL_ID);
    let server = launch(root, &file_profile).await;
    let mut client = connect(&server).await;
    let created = client.rpc("session.create", json!({"cwd":root})).await;
    assert_ok(&created);
    let params = json!({"sessionId":created["result"]["sessionId"]});
    drop(client);
    shutdown(server).await;

    write_config(root, "other", MODEL_ID);
    for profile in [&product, &file_profile] {
        let server = launch(root, profile).await;
        let reply = connect(&server)
            .await
            .rpc("session.attach", params.clone())
            .await;
        let message = reply["error"]["message"].as_str().expect("attach failed");
        assert_eq!(
            reply["error"]["data"]["appError"], "session_invalid_input",
            "{reply}"
        );
        for hint in ["profile mismatch", "file-only", "--model-config", "--home"] {
            assert!(message.contains(hint), "{reply}");
        }
        shutdown(server).await;
    }

    write_config(root, "file-only", "other-model");
    let server = launch(root, &file_profile).await;
    let reply = connect(&server)
        .await
        .rpc("session.attach", params.clone())
        .await;
    let message = reply["error"]["message"].as_str().expect("attach failed");
    assert_eq!(
        reply["error"]["data"]["appError"], "session_read_failed",
        "{reply}"
    );
    assert!(!message.contains("profile mismatch"), "{reply}");
    shutdown(server).await;

    write_config(root, "file-only", MODEL_ID);
    let server = launch(root, &file_profile).await;
    assert_ok(&connect(&server).await.rpc("session.attach", params).await);
    shutdown(server).await;

    // A real file profile can use the same model ID as an unbound import.
    let default = AgentConfig::default().model;
    write_config(root, &default.provider_id, &default.model_id);
    let server = launch(root, &file_profile).await;
    let created = connect(&server)
        .await
        .rpc("session.create", json!({"cwd":root}))
        .await;
    assert_ok(&created);
    shutdown(server).await;
    let server = launch(root, &product).await;
    let reply = connect(&server)
        .await
        .rpc(
            "session.attach",
            json!({"sessionId":created["result"]["sessionId"]}),
        )
        .await;
    assert_eq!(
        reply["error"]["data"]["appError"], "session_invalid_input",
        "{reply}"
    );
    shutdown(server).await;
}

fn write_config(directory: &Path, provider: &str, model: &str) {
    let path = directory.join("models.json");
    std::fs::write(
        &path,
        json!({
            "defaultModel":{"providerId":provider,"modelId":model},
            "providers":[{
                "id":provider,
                "kind":"openai-compatible",
                "baseUrl":"http://127.0.0.1:1/v1",
                "models":[{
                    "id":model,
                    "contextWindow":PROFILE_WINDOW,
                    "maxOutputTokens":4_096,
                    "config":{"maxTokens":4_096}
                }]
            }]
        })
        .to_string(),
    )
    .unwrap();
}

fn configured_models(directory: &Path) -> Arc<AimuxModels> {
    write_config(directory, PROVIDER_ID, MODEL_ID);
    Arc::new(
        AimuxModels::from_config(ModelConfigFile::load(&directory.join("models.json")).unwrap())
            .unwrap(),
    )
}

async fn launch_configured(native: &Path, models: Arc<AimuxModels>) -> RunningServer {
    use std::os::unix::fs::PermissionsExt;
    let socket = native.join("configured/server.sock");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    std::fs::set_permissions(
        socket.parent().unwrap(),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))));
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::process,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    defaults::install_compaction(
        &mut builder,
        models.clone(),
        ProductSummaryStrategyConfig::default(),
    );
    dim_agent_aimux::install(&mut builder);
    dim_app_server::collaboration::install(&mut builder);
    serve(
        builder,
        ServerConfig {
            unix_path: Some(socket),
            model_catalog: Some(models),
            target_home: Some(native.to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn attach_rolls_back_a_scoped_route_to_the_pre_adoption_selection() {
    tokio::time::timeout(Duration::from_secs(180), async {
        let directory = std::path::PathBuf::from("/tmp")
            .join(format!("dim-route-rollback-{}", uuid::Uuid::new_v4().simple()));
        let home = directory.join("home");
        let native = directory.join("native");
        let work = directory.join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&native).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let models = configured_models(&directory);

        let configured = launch_configured(&native, models).await;
        let mut client = Client::new_version(&configured, false, 3).await;
        let created = client.rpc("session.create", json!({"cwd":work})).await;
        assert_ok(&created);
        let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
        let session = configured
            .agent()
            .unwrap()
            .get_session(&session_id)
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let ready = session
                    .line("main")
                    .ok()
                    .and_then(|line| line.get::<PromptSnapshot>())
                    .and_then(|state| state.configuration)
                    .is_some();
                if ready {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        drop(session);
        drop(client);
        configured.shutdown();
        configured.join().await.unwrap();

        let (server, _) = launch_with_agent(
            Arc::new(MockTools),
            ServerConfig {
                product_home: Some(home.clone()),
                target_home: Some(native.clone()),
                idle_unload_after: Duration::from_secs(3600),
                ..Default::default()
            },
        )
        .await;
        let provider_service = server.service::<ProviderService>().unwrap();
        let mut client = Client::new_version(&server, false, 3).await;
        let capabilities = dim_agent_types::CatalogCapabilities::with_limits(32_000, 2_048);
        assert_ok(
            &client
                .rpc(
                    "provider.create",
                    json!({
                        "providerId":PROVIDER_ID,
                        "displayName":"Fixture",
                        "connection":{
                            "driverKind":"openai-compatible",
                            "baseUrl":"http://127.0.0.1:1/v1",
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
                    "provider.routes.set",
                    json!({
                        "providerId":PROVIDER_ID,
                        "connection":{
                            "baseUrl":"http://127.0.0.1:1/v1",
                            "apiFormat":"openai-compatible"
                        }
                    }),
                )
                .await,
        );

        let attached = {
            let hold = hold_before_startup_retain(&provider_service);
            let attach = client.rpc("session.attach", json!({"sessionId":session_id}));
            tokio::pin!(attach);
            tokio::select! {
                biased;
                result = &mut attach => panic!("attach finished before the retention hold: {result:?}"),
                entered = tokio::time::timeout(
                    Duration::from_secs(10),
                    hold.entered.notified(),
                ) => {
                    assert!(entered.is_ok(), "attach did not reach retention");
                }
            }
            cancel_provider_stop(&provider_service);
            hold.release.notify_one();
            attach.await
        };
        assert!(
            attached.get("error").is_some(),
            "the refused retention reports an error: {attached}"
        );

        let session = server
            .agent()
            .unwrap()
            .get_session(&session_id)
            .unwrap();
        let state = session
            .line("main")
            .map(|line| line.get::<PromptSnapshot>())
            .unwrap()
            .unwrap();
        assert!(
            state.configuration.unwrap().capability_snapshot.is_none(),
            "the rollback keeps the pre-adoption selection"
        );
        drop(session);
        drop(client);
        server.shutdown();
        server.join().await.unwrap();

        let db = rusqlite::Connection::open_with_flags(
            native.join("dimcode.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let config: String = db
            .query_row(
                "SELECT config FROM agent_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let config: Value = serde_json::from_str(&config).unwrap();
        assert!(
            config["model"]["capabilitySnapshot"].is_null(),
            "the stored Session configuration keeps no snapshot: {config}"
        );
        let configured: Vec<Value> = {
            let mut statement = db
                .prepare(
                    "SELECT body FROM timeline_events WHERE session_id=?1 AND kind='context/configured' ORDER BY rowid",
                )
                .unwrap();
            statement
                .query_map([session_id.as_str()], |row| row.get::<_, String>(0))
                .unwrap()
                .map(|raw| serde_json::from_str(&raw.unwrap()).unwrap())
                .collect()
        };
        let settings = |event: &Value| event["record"]["event"]["data"]["settings"].clone();
        assert!(
            configured.iter().any(|event| {
                let settings = settings(event);
                let snapshot = &settings["capabilitySnapshot"];
                snapshot.is_object() && snapshot["target"]["providerId"] != json!(PROVIDER_ID)
            }),
            "the scoped route wrote its own selection: {configured:?}"
        );
        assert!(
            !configured.iter().any(|event| {
                settings(event)["capabilitySnapshot"]["target"]["providerId"] == json!(PROVIDER_ID)
            }),
            "the adopted selection was never written back: {configured:?}"
        );
        assert!(
            settings(configured.last().unwrap())["capabilitySnapshot"].is_null(),
            "the newest configuration is the pre-adoption selection: {configured:?}"
        );
        std::fs::remove_dir_all(directory).unwrap();
    })
    .await
    .expect("the scoped-route rollback flow");
}
