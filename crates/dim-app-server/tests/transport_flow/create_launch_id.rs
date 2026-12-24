use super::deletion::eventually;
use super::*;
use dim_agent_runtime::PartScope;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use tokio_postgres::NoTls;

#[derive(Clone)]
struct Backend {
    postgres: Option<PathBuf>,
}

impl Backend {
    fn postgres() -> Self {
        let file =
            std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
        Self {
            postgres: Some(file.into()),
        }
    }
}

fn config(home: &Path, backend: &Backend) -> ServerConfig {
    ServerConfig {
        database_path: Some(home.join(if backend.postgres.is_some() {
            "local.sqlite"
        } else {
            "dimcode.sqlite"
        })),
        session_postgres_url_file: backend.postgres.clone(),
        idle_unload_after: Duration::from_millis(150),
        ..Default::default()
    }
}

async fn start(home: &Path, backend: &Backend) -> RunningServer {
    launch_with_agent(Arc::new(MockTools), config(home, backend))
        .await
        .0
}

fn product_config(home: &Path, backend: &Backend) -> ServerConfig {
    ServerConfig {
        product_home: Some(home.to_owned()),
        target_home: Some(home.join("native")),
        session_postgres_url_file: backend.postgres.clone(),
        idle_unload_after: Duration::from_secs(3600),
        ..Default::default()
    }
}

async fn stored_fingerprint(backend: &Backend, home: &Path, launch_id: &str) -> String {
    match &backend.postgres {
        None => {
            let connection = Connection::open(home.join("native/dimcode.sqlite"))
                .or_else(|_| Connection::open(home.join("dimcode.sqlite")))
                .unwrap();
            connection
                .query_row(
                    "SELECT fingerprint FROM session_launch_keys WHERE launch_id=?1",
                    [launch_id],
                    |row| row.get(0),
                )
                .unwrap()
        }
        Some(file) => {
            let url = std::fs::read_to_string(file).unwrap();
            let (client, connection) = tokio_postgres::connect(url.trim(), NoTls).await.unwrap();
            tokio::spawn(connection);
            let row = client
                .query_one(
                    "SELECT fingerprint FROM session_launch_keys WHERE launch_id=$1",
                    &[&launch_id],
                )
                .await
                .unwrap();
            row.get(0)
        }
    }
}

fn request(cwd: &str, launch_id: &str) -> Value {
    json!({
        "cwd": cwd,
        "launchId": launch_id,
        "tools": [],
        "permissionPolicy": {"allowedTools": [], "disallowedTools": []},
        "interactive": true,
        "language": "en",
        "toolMode": "normal",
        "origin": "client",
    })
}

async fn published_rows(backend: &Backend, home: &Path, launch_id: &str) -> i64 {
    match &backend.postgres {
        None => {
            let connection = Connection::open(home.join("dimcode.sqlite")).unwrap();
            connection
                .query_row(
                    "SELECT count(*) FROM session_launch_keys \
                     WHERE launch_id=?1 AND published=1",
                    [launch_id],
                    |row| row.get(0),
                )
                .unwrap()
        }
        Some(file) => {
            let url = std::fs::read_to_string(file).unwrap();
            let (client, connection) = tokio_postgres::connect(url.trim(), NoTls).await.unwrap();
            tokio::spawn(connection);
            let row = client
                .query_one(
                    "SELECT count(*) FROM session_launch_keys \
                     WHERE launch_id=$1 AND published=TRUE",
                    &[&launch_id],
                )
                .await
                .unwrap();
            row.get(0)
        }
    }
}

async fn seed_foreign_key(backend: &Backend, home: &Path, launch_id: &str) {
    let fingerprint = "{\"entry\":\"sessions.launch\"}";
    match &backend.postgres {
        None => {
            let connection = Connection::open(home.join("dimcode.sqlite")).unwrap();
            connection.busy_timeout(Duration::from_secs(5)).unwrap();
            connection
                .execute(
                    "INSERT INTO session_launch_keys \
                     (launch_id, fingerprint, created_at_ms) VALUES (?1, ?2, ?3)",
                    rusqlite::params![launch_id, fingerprint, 0],
                )
                .unwrap();
        }
        Some(file) => {
            let url = std::fs::read_to_string(file).unwrap();
            let (client, connection) = tokio_postgres::connect(url.trim(), NoTls).await.unwrap();
            tokio::spawn(connection);
            client
                .execute(
                    "INSERT INTO session_launch_keys \
                     (launch_id, fingerprint, created_at_ms) VALUES ($1, $2, $3)",
                    &[&launch_id, &fingerprint, &0_i64],
                )
                .await
                .unwrap();
        }
    }
}

fn assert_same_creation(actual: &Value, expected: &Value) {
    assert_eq!(actual["sessionId"], expected["sessionId"]);
    assert_eq!(actual["model"], expected["model"]);
    assert_eq!(actual["modelPreferences"], expected["modelPreferences"]);
    assert_eq!(actual["worktree"], expected["worktree"]);
    assert!(
        actual["sequence"].as_u64().unwrap() >= expected["sequence"].as_u64().unwrap(),
        "{actual} vs {expected}"
    );
}

async fn catalog_count(client: &mut Client, cwd: &str) -> usize {
    let reply = client.rpc("session.catalog", json!({"cwd": cwd})).await;
    assert_ok(&reply);
    reply["result"]["sessions"].as_array().unwrap().len()
}

async fn retries_return_the_same_session(postgres: Option<PathBuf>) {
    let home = tempfile::tempdir().unwrap();
    let backend = Backend { postgres };
    let server = start(home.path(), &backend).await;
    let cwd = home
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let key = format!("create:{}", uuid::Uuid::new_v4());
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.create.launchId"))
    );
    let first = client.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&first);
    let first = first["result"].clone();
    let session_id = first["sessionId"].as_str().unwrap().to_owned();
    let second = client.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&second);
    assert_same_creation(&second["result"], &first);

    let mut reconnected = Client::new_version(&server, false, 3).await;
    let third = reconnected.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&third);
    assert_same_creation(&third["result"], &first);
    assert_eq!(catalog_count(&mut reconnected, &cwd).await, 1);

    drop(client);
    let agent = server.agent().unwrap();
    eventually("the created Session unloads while idle", || {
        agent.get_session(&session_id).is_none()
    })
    .await;
    let fourth = reconnected.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&fourth);
    assert_same_creation(&fourth["result"], &first);
    assert!(
        agent.get_session(&session_id).is_none(),
        "a same-key retry must not load the idle Session"
    );
    drop(agent);
    drop(reconnected);
    server.shutdown();
    server.join().await.unwrap();

    let server = start(home.path(), &backend).await;
    let mut restarted = Client::new_version(&server, false, 3).await;
    let fifth = restarted.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&fifth);
    assert_same_creation(&fifth["result"], &first);
    assert_eq!(catalog_count(&mut restarted, &cwd).await, 1);
    assert!(
        server.agent().unwrap().get_session(&session_id).is_none(),
        "a retry after restart must not load the Session"
    );
    server.shutdown();
    server.join().await.unwrap();
}

struct HoldSession {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl rutis::Plugin for HoldSession {
    type Deps = ();

    fn name(&self) -> &str {
        "CreateLaunchHold"
    }

    async fn apply(&self, _ctx: &rutis::Ctx, (): Self::Deps) -> rutis::Result {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(())
    }
}

async fn one_concurrent_creator_wins(postgres: Option<PathBuf>) {
    let home = tempfile::tempdir().unwrap();
    let backend = Backend { postgres };
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let server = launch_with(Arc::new(MockTools), config(home.path(), &backend), {
        let entered = entered.clone();
        let release = release.clone();
        move |builder| {
            builder.require_feature(Feature::new("CreateLaunchHold").when(
                PartScope::Session,
                "CreateLaunchHold",
                move |_mount| {
                    Ok(Some(Box::new(HoldSession {
                        entered: entered.clone(),
                        release: release.clone(),
                    })))
                },
            ));
        }
    })
    .await
    .0;
    let cwd = home
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let key = format!("concurrent:{}", uuid::Uuid::new_v4());
    let mut first = Client::new_version(&server, false, 3).await;
    let mut second = Client::new_version(&server, false, 3).await;
    let sent = first.send("session.create", request(&cwd, &key)).await;
    settled("the first creation reaches its mount", entered.notified()).await;
    let losing = second.rpc("session.create", request(&cwd, &key)).await;
    assert_eq!(losing["error"]["code"], -32000, "{losing}");
    assert_eq!(
        losing["error"]["data"]["appError"], "service_reloading",
        "{losing}"
    );
    release.notify_one();
    let created = first.response(sent).await;
    assert_ok(&created);
    let retried = second.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&retried);
    assert_same_creation(&retried["result"], &created["result"]);
    assert_eq!(catalog_count(&mut second, &cwd).await, 1);
    server.shutdown();
    server.join().await.unwrap();
}

async fn failures_release_the_key(postgres: Option<PathBuf>) {
    let home = tempfile::tempdir().unwrap();
    let backend = Backend { postgres };
    let failed = Arc::new(std::sync::Mutex::new(None::<String>));
    let fail_once = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let server = launch_with(Arc::new(MockTools), config(home.path(), &backend), {
        let failed = failed.clone();
        let fail_once = fail_once.clone();
        move |builder| {
            builder.require_feature(Feature::new("FailCreateMount").when(
                PartScope::Session,
                "FailCreateMount",
                move |mount| {
                    if fail_once.swap(false, std::sync::atomic::Ordering::AcqRel) {
                        *failed.lock().unwrap() = Some(mount.session_id.to_owned());
                        return Err(rutis::host::ErrorKind::PluginFailed(
                            "create fixture refused its mount".into(),
                        )
                        .into());
                    }
                    Ok(None)
                },
            ));
        }
    })
    .await
    .0;
    let cwd = home
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let key = format!("failure:{}", uuid::Uuid::new_v4());
    let mut client = Client::new_version(&server, false, 3).await;
    let mut invalid = request(&cwd, &key);
    invalid["tools"] = json!([""]);
    let rejected = client.rpc("session.create", invalid).await;
    assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
    assert_eq!(
        rejected["error"]["data"]["appError"], "invalid_params",
        "{rejected}"
    );
    assert_eq!(published_rows(&backend, home.path(), &key).await, 0);

    let refused = client.rpc("session.create", request(&cwd, &key)).await;
    assert!(refused.get("error").is_some(), "{refused}");
    let refused_id = failed
        .lock()
        .unwrap()
        .clone()
        .expect("the failed mount reported its Session");
    assert_eq!(
        published_rows(&backend, home.path(), &key).await,
        0,
        "a failed creation must not publish its key"
    );
    let deleted = client
        .rpc("session.delete", json!({"sessionId": refused_id}))
        .await;
    assert_ok(&deleted);
    assert_eq!(deleted["result"]["deleted"], false, "{deleted}");

    let retried = client.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&retried);
    assert_ne!(retried["result"]["sessionId"], json!(refused_id));
    assert_eq!(published_rows(&backend, home.path(), &key).await, 1);
    server.shutdown();
    server.join().await.unwrap();
}

async fn changed_content_conflicts_without_creating(postgres: Option<PathBuf>) {
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let backend = Backend { postgres };
    let server = start(home.path(), &backend).await;
    let cwd = home
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let key = format!("conflict:{}", uuid::Uuid::new_v4());
    let mut client = Client::new_version(&server, false, 3).await;
    let first = client.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&first);
    let first = first["result"].clone();
    let baseline = catalog_count(&mut client, &cwd).await;
    let changed = [
        ("cwd", json!(other.path().to_string_lossy())),
        ("model", json!({"provider": "fixture", "modelId": "other"})),
        (
            "permissionPolicy",
            json!({"preset": "full-access", "allowedTools": [], "disallowedTools": []}),
        ),
        ("tools", json!(["wait"])),
        ("worktree", json!({})),
        ("origin", json!("acp")),
        ("interactive", json!(false)),
        ("language", json!("zh-CN")),
        ("toolMode", json!("shell")),
    ];
    for (field, value) in changed {
        let mut retry = request(&cwd, &key);
        retry[field] = value;
        let conflict = client.rpc("session.create", retry).await;
        assert_eq!(conflict["error"]["code"], -32000, "{field}: {conflict}");
        assert_eq!(
            conflict["error"]["data"]["appError"], "session_launch_conflict",
            "{field}: {conflict}"
        );
        assert_eq!(catalog_count(&mut client, &cwd).await, baseline);
    }
    let retried = client.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&retried);
    assert_same_creation(&retried["result"], &first);

    let foreign = format!("foreign:{}", uuid::Uuid::new_v4());
    seed_foreign_key(&backend, home.path(), &foreign).await;
    let conflict = client.rpc("session.create", request(&cwd, &foreign)).await;
    assert_eq!(conflict["error"]["code"], -32000, "{conflict}");
    assert_eq!(
        conflict["error"]["data"]["appError"], "session_launch_conflict",
        "{conflict}"
    );
    assert_eq!(catalog_count(&mut client, &cwd).await, baseline);
    server.shutdown();
    server.join().await.unwrap();
}

async fn closed_and_deleted_sessions_report_their_identity(postgres: Option<PathBuf>) {
    let home = tempfile::tempdir().unwrap();
    let backend = Backend { postgres };
    let server = start(home.path(), &backend).await;
    let cwd = home
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let key = format!("closed:{}", uuid::Uuid::new_v4());
    let mut client = Client::new_version(&server, false, 3).await;
    let first = client.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&first);
    let first = first["result"].clone();
    let session_id = first["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId": session_id}))
            .await,
    );
    let closed = client.rpc("session.create", request(&cwd, &key)).await;
    assert_eq!(closed["error"]["code"], -32000, "{closed}");
    assert_eq!(
        closed["error"]["data"]["appError"], "session_closed",
        "{closed}"
    );
    assert_eq!(closed["error"]["data"]["sessionId"], json!(session_id));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = start(home.path(), &backend).await;
    let mut restarted = Client::new_version(&server, false, 3).await;
    let recovered = restarted.rpc("session.create", request(&cwd, &key)).await;
    assert_ok(&recovered);
    assert_same_creation(&recovered["result"], &first);
    assert!(
        server.agent().unwrap().get_session(&session_id).is_none(),
        "a restart retry must not load the Session"
    );
    let deleted = restarted
        .rpc("session.delete", json!({"sessionId": session_id}))
        .await;
    assert_ok(&deleted);
    assert_eq!(deleted["result"]["deleted"], true, "{deleted}");
    let after_delete = restarted.rpc("session.create", request(&cwd, &key)).await;
    assert_eq!(
        after_delete["error"]["data"]["appError"], "session_closed",
        "{after_delete}"
    );
    assert_eq!(
        after_delete["error"]["data"]["sessionId"],
        json!(session_id)
    );
    drop(restarted);
    server.shutdown();
    server.join().await.unwrap();

    let server = start(home.path(), &backend).await;
    let mut after_restart = Client::new_version(&server, false, 3).await;
    let deleted_retry = after_restart
        .rpc("session.create", request(&cwd, &key))
        .await;
    assert_eq!(
        deleted_retry["error"]["data"]["appError"], "session_closed",
        "{deleted_retry}"
    );
    assert_eq!(
        deleted_retry["error"]["data"]["sessionId"],
        json!(session_id)
    );
    server.shutdown();
    server.join().await.unwrap();
}

async fn validation_and_feature_contract(postgres: Option<PathBuf>) {
    let bare_home = tempfile::tempdir().unwrap();
    let bare = launch_with_agent(Arc::new(MockTools), ServerConfig::default())
        .await
        .0;
    let mut bare_client = Client::new_version(&bare, false, 3).await;
    assert!(
        !bare_client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.create.launchId"))
    );
    let bare_cwd = bare_home.path().to_string_lossy().into_owned();
    let unavailable = bare_client
        .rpc("session.create", request(&bare_cwd, "no-store"))
        .await;
    assert_eq!(unavailable["error"]["code"], -32602, "{unavailable}");
    assert_eq!(
        unavailable["error"]["data"]["appError"], "invalid_params",
        "{unavailable}"
    );
    let unchanged = bare_client
        .rpc("session.create", json!({"cwd": bare_cwd.clone()}))
        .await;
    assert_ok(&unchanged);
    bare.shutdown();
    bare.join().await.unwrap();

    let home = tempfile::tempdir().unwrap();
    let backend = Backend { postgres };
    let server = start(home.path(), &backend).await;
    let cwd = home
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.create.launchId"))
    );
    for launch_id in [json!(""), json!("x".repeat(257)), json!(null)] {
        let invalid = client
            .rpc(
                "session.create",
                json!({"cwd": cwd.clone(), "launchId": launch_id}),
            )
            .await;
        assert_eq!(invalid["error"]["code"], -32602, "{invalid}");
        assert_eq!(
            invalid["error"]["data"]["appError"], "invalid_params",
            "{invalid}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn startup_retries_and_secret_digests(postgres: Option<PathBuf>) {
    let home = tempfile::tempdir().unwrap();
    let backend = Backend { postgres };
    let server = launch_with_agent(Arc::new(MockTools), product_config(home.path(), &backend))
        .await
        .0;
    let cwd = home
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let key = format!("startup:{}", uuid::Uuid::new_v4());
    let mut client = Client::new_version(&server, false, 3).await;
    let startup = json!({
        "connection": {
            "apiFormat": "openai-chat",
            "baseUrl": "http://127.0.0.1:9/v1",
            "apiKey": "startup-secret-key",
            "headers": {"X-Startup-Token": "startup-secret-header"},
        },
        "contextWindow": 64000,
        "maxOutputTokens": 2048,
        "autoCompactWindow": 48000,
    });
    let request = json!({
        "cwd": cwd,
        "launchId": key.clone(),
        "model": {"modelId": "startup-fixture"},
        "startup": startup,
    });
    let first = client.rpc("session.create", request.clone()).await;
    assert_ok(&first);
    let first = first["result"].clone();
    let retried = client.rpc("session.create", request.clone()).await;
    assert_ok(&retried);
    assert_same_creation(&retried["result"], &first);
    assert_eq!(catalog_count(&mut client, &cwd).await, 1);
    let mut changed = request.clone();
    changed["startup"]["contextWindow"] = json!(32000);
    let conflict = client.rpc("session.create", changed).await;
    assert_eq!(
        conflict["error"]["data"]["appError"], "session_launch_conflict",
        "{conflict}"
    );
    let fingerprint = stored_fingerprint(&backend, home.path(), &key).await;
    assert!(
        fingerprint.contains("\"entry\":\"session.create\""),
        "{fingerprint}"
    );
    for secret in ["startup-secret-key", "startup-secret-header"] {
        assert!(
            !fingerprint.contains(secret),
            "{secret} leaked into {fingerprint}"
        );
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_with_agent(Arc::new(MockTools), product_config(home.path(), &backend))
        .await
        .0;
    let mut restarted = Client::new_version(&server, false, 3).await;
    let recovered = restarted.rpc("session.create", request).await;
    assert_ok(&recovered);
    assert_same_creation(&recovered["result"], &first);
    server.shutdown();
    server.join().await.unwrap();
}

fn git_repo(home: &Path) -> PathBuf {
    let repo = home.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("seed.txt"), "seed").unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "initial",
    ]);
    repo
}

async fn select_fixture_model(client: &mut Client) {
    let provider = uuid::Uuid::new_v4().to_string();
    let capabilities = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": provider.clone(),
                    "displayName": "Fixture",
                    "connection": {
                        "driverKind": "openai-compatible",
                        "baseUrl": "http://127.0.0.1:9/v1",
                        "auth": {"type": "anonymous"},
                    },
                    "models": [{
                        "modelId": "alpha",
                        "displayName": "alpha",
                        "status": "active",
                        "capabilities": capabilities,
                    }],
                    "enabled": true,
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId": provider, "modelId": "alpha"}),
            )
            .await,
    );
}

async fn worktree_retry_is_stable(postgres: Option<PathBuf>) {
    let home = tempfile::tempdir().unwrap();
    let backend = Backend { postgres };
    let repo = git_repo(home.path());
    let cwd = repo.canonicalize().unwrap().to_string_lossy().into_owned();
    let server = launch_with_agent(Arc::new(MockTools), product_config(home.path(), &backend))
        .await
        .0;
    let mut client = Client::new_version(&server, false, 3).await;
    select_fixture_model(&mut client).await;
    let key = format!("worktree:{}", uuid::Uuid::new_v4());
    let request = json!({"cwd": cwd, "launchId": key, "worktree": {}});
    let first = client.rpc("session.create", request.clone()).await;
    assert_ok(&first);
    let first = first["result"].clone();
    assert!(first["worktree"]["taskId"].is_string(), "{first}");
    let retried = client.rpc("session.create", request.clone()).await;
    assert_ok(&retried);
    assert_same_creation(&retried["result"], &first);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_with_agent(Arc::new(MockTools), product_config(home.path(), &backend))
        .await
        .0;
    let mut restarted = Client::new_version(&server, false, 3).await;
    let recovered = restarted.rpc("session.create", request).await;
    assert_ok(&recovered);
    assert_same_creation(&recovered["result"], &first);
    server.shutdown();
    server.join().await.unwrap();
}

fn postgres_file() -> PathBuf {
    Backend::postgres().postgres.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_launch_id_retries_return_the_same_session() {
    retries_return_the_same_session(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_create_launch_id_retries_return_the_same_session() {
    retries_return_the_same_session(Some(postgres_file())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_launch_id_allows_one_concurrent_creator() {
    one_concurrent_creator_wins(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_create_launch_id_allows_one_concurrent_creator() {
    one_concurrent_creator_wins(Some(postgres_file())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_launch_id_failures_release_the_key() {
    failures_release_the_key(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_create_launch_id_failures_release_the_key() {
    failures_release_the_key(Some(postgres_file())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_launch_id_rejects_changed_content() {
    changed_content_conflicts_without_creating(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_create_launch_id_rejects_changed_content() {
    changed_content_conflicts_without_creating(Some(postgres_file())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_launch_id_reports_closed_and_deleted_sessions() {
    closed_and_deleted_sessions_report_their_identity(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_create_launch_id_reports_closed_and_deleted_sessions() {
    closed_and_deleted_sessions_report_their_identity(Some(postgres_file())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_launch_id_validation_and_features() {
    validation_and_feature_contract(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_create_launch_id_validation_and_features() {
    validation_and_feature_contract(Some(postgres_file())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_launch_id_startup_retries_and_hashes_secrets() {
    startup_retries_and_secret_digests(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_create_launch_id_startup_retries_and_hashes_secrets() {
    startup_retries_and_secret_digests(Some(postgres_file())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_launch_id_worktree_result_is_stable() {
    worktree_retry_is_stable(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_create_launch_id_worktree_result_is_stable() {
    worktree_retry_is_stable(Some(postgres_file())).await;
}

async fn skills_join_the_launch_fingerprint(postgres: Option<PathBuf>) {
    let home = tempfile::tempdir().unwrap();
    let backend = Backend { postgres };
    let server = launch_with_agent(Arc::new(MockTools), product_config(home.path(), &backend))
        .await
        .0;
    let cwd = home
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut client = Client::new_version(&server, false, 3).await;
    select_fixture_model(&mut client).await;
    let key = format!("skills:{}", uuid::Uuid::new_v4());
    let selected = json!({"cwd": cwd, "launchId": key, "skills": ["docs-style"]});
    let first = client.rpc("session.create", selected.clone()).await;
    assert_ok(&first);
    let retried = client.rpc("session.create", selected.clone()).await;
    assert_ok(&retried);
    assert_same_creation(&retried["result"], &first["result"]);
    let mut changed = selected;
    changed["skills"] = json!([]);
    let conflict = client.rpc("session.create", changed).await;
    assert_eq!(
        conflict["error"]["data"]["appError"], "session_launch_conflict",
        "{conflict}"
    );
    let fingerprint = stored_fingerprint(&backend, home.path(), &key).await;
    assert!(
        fingerprint.contains("\"skills\":[\"docs-style\"]"),
        "{fingerprint}"
    );

    let bare_key = format!("skills:{}", uuid::Uuid::new_v4());
    let bare = json!({"cwd": cwd, "launchId": bare_key});
    assert_ok(&client.rpc("session.create", bare).await);
    let fingerprint = stored_fingerprint(&backend, home.path(), &bare_key).await;
    assert!(!fingerprint.contains("\"skills\""), "{fingerprint}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_launch_id_fingerprints_the_skill_selection() {
    skills_join_the_launch_fingerprint(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_create_launch_id_fingerprints_the_skill_selection() {
    skills_join_the_launch_fingerprint(Some(postgres_file())).await;
}
