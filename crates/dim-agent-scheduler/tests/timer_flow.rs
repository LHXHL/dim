//! The timer through a real App Server: an `at` job runs once when its
//! instant arrives, and then the job is disabled.
use dim_agent_capabilities::{defaults, history::HistoryRenderer, host::*};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_agent_scheduler::{SchedulerTexts, install_with_testing, testing};
use dim_agent_types::*;
use dim_app_server::{RunningServer, ServerConfig, serve};
use dim_client::{Client, ConnectionConfig, Server};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// Replies with queued tool batches, then with text; keeps every request.
#[derive(Default)]
struct Script {
    batches: Mutex<VecDeque<Vec<ToolCall>>>,
    requests: Mutex<Vec<Arc<ModelRequest>>>,
}

impl ModelDriver for Script {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request);
            let id = format!("m{}", self.requests.lock().unwrap().len());
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: id.clone(),
            })];
            let reason = match self.batches.lock().unwrap().pop_front() {
                Some(calls) => {
                    for call in calls {
                        chunks.push(Ok(ModelChunk::ToolStart {
                            id: call.id.clone(),
                            name: call.name.clone(),
                        }));
                        chunks.push(Ok(ModelChunk::ToolUse(call)));
                    }
                    ModelStopReason::ToolUse
                }
                None => {
                    chunks.push(Ok(ModelChunk::Text("done".into())));
                    chunks.push(Ok(ModelChunk::TextEnd));
                    ModelStopReason::EndTurn
                }
            };
            chunks.push(Ok(ModelChunk::MessageStop {
                message_id: id,
                reason,
            }));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

/// A selected model, as the App Server's profile needs before a Session runs.
/// The scripted model answers every request, so the endpoint is never called.
const PROVIDER: &str = "018ec73f-0000-7000-8000-000000000007";

async fn select_model(client: &mut Client) {
    let entry = |id: &str, efforts: &[&str]| {
        let capabilities = CatalogCapabilities {
            reasoning: true,
            ..CatalogCapabilities::with_limits(128_000, 16_384)
        };
        json!({"modelId": id, "displayName": id, "status": "active",
            "capabilities": capabilities,
            "metadata": {"reasoning": {"supported": true, "effort": "low", "effortOptions": efforts}}})
    };
    client
        .rpc(
            "provider.create",
            json!({"providerId": PROVIDER, "displayName": "Fixture",
                "connection": {"driverKind": "openai-compatible", "baseUrl": "http://localhost/v1",
                    "auth": {"type": "anonymous"}},
                "models": [entry("fixture", &["low", "medium"]), entry("profile", &["low", "medium"]),
                    entry("pinned", &["low", "high"]), entry("retired", &["low", "high"])],
                "enabled": true}),
        )
        .await
        .unwrap();
    client
        .rpc(
            "provider.select",
            json!({"providerId": PROVIDER, "modelId": "fixture"}),
        )
        .await
        .unwrap();
}

async fn start(home: &Path, model: &Arc<Script>) -> (RunningServer, Client) {
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir_all(home.join("scheduler")).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_hosts_with_model(&mut builder, HistoryRenderer::default(), model.clone());
    install_with_testing(
        &mut builder,
        SchedulerTexts::default(),
        testing::TestingOptions {
            holds: Arc::new(testing::Holds::default()),
            clock: testing::clock(home),
            signals: testing::signals(home),
        },
    )
    .unwrap();
    let server = serve(
        builder,
        ServerConfig {
            startup_timeout: Duration::from_secs(60),
            database_path: Some(home.join("dimcode.sqlite")),
            product_home: Some(home.to_owned()),
            unix_path: Some(home.join("native.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let config = ConnectionConfig {
        endpoint: server.unix_path.clone().unwrap(),
        server: Server {
            program: std::env::current_exe().unwrap(),
            embedded: false,
        },
        profile: None,
        client_kind: "cli",
        client_name: "scheduler-timer-test",
        protocol_version: 4,
    };
    let client = Client::connect(&config).await.unwrap();
    (server, client)
}

fn instant_in(secs: i64) -> String {
    (jiff::Timestamp::now() + jiff::SignedDuration::from_secs(secs))
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

async fn settled(client: &mut Client, job_id: &Value) -> Value {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let history: Value = client
                .typed("schedule.history", json!({"job_id": job_id}))
                .await
                .unwrap();
            if let Some(run) = history["runs"].as_array().unwrap().first().cloned()
                && run["state"] != json!("delivering")
            {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the window's delivery settles")
}

async fn wait_for_disabled_jobs(client: &mut Client, count: usize) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
            let jobs = listed["jobs"].as_array().unwrap();
            if jobs.len() == count && jobs.iter().all(|job| job["enabled"] == false) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the scheduler persisted the one-shot jobs as disabled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_at_job_runs_once_when_its_instant_arrives_and_then_disables() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("schedule.json"),
        json!({"jobs": [], "max_concurrent_runs": 17}).to_string(),
    )
    .unwrap();

    let model = Arc::new(Script::default());
    let (server, mut client) = start(home.path(), &model).await;
    select_model(&mut client).await;

    let at = instant_in(3);
    let saved: Value = client
        .typed(
            "schedule.save",
            json!({"job": {"name": "once", "schedule": {"at": at},
                "prompt": "Summarize the day.",
                "target": {"kind": "launch", "cwd": home.path()}}}),
        )
        .await
        .unwrap();
    let job_id = &saved["job"]["id"];
    let run = settled(&mut client, job_id).await;
    assert_eq!(run["window"], at.as_str(), "{run}");
    assert_eq!(run["state"], "delivered", "{run}");

    let history: Value = client
        .typed("schedule.history", json!({"job_id": job_id}))
        .await
        .unwrap();
    assert_eq!(
        history["runs"].as_array().unwrap().len(),
        1,
        "one window, one run: {history}"
    );

    wait_for_disabled_jobs(&mut client, 1).await;

    let body: String = rusqlite::Connection::open(home.path().join("dimcode.sqlite"))
        .unwrap()
        .query_row(
            "SELECT document FROM settings_documents WHERE source = 'user/schedule'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let document: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(document["max_concurrent_runs"], 17, "{document}");
    assert!(document.get("format_version").is_none(), "{document}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scheduled_launches_adopt_pinned_choices_and_reject_unavailable_models() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let (server, mut client) = start(home.path(), &model).await;
    assert_eq!(
        client.rpc("schedule.list", json!({})).await.unwrap(),
        json!({"jobs": [], "launch_model_overrides": true})
    );
    select_model(&mut client).await;
    client
        .rpc(
            "provider.preferences.update",
            json!({"providerId": PROVIDER, "expectedVersion": 1, "modelId": "profile",
                "patch": {"reasoningEffort": {"action": "set", "value": "medium"}}}),
        )
        .await
        .unwrap();
    let profile = client
        .rpc(
            "agent.create",
            json!({"profile": {"name": "Fixture agent", "description": "Scheduler fixture",
                "systemPrompt": "Respond briefly.", "tools": [],
                "model": {"providerId": PROVIDER, "modelId": "profile"}}}),
        )
        .await
        .unwrap();
    let agent = profile["agentId"].as_str().expect("fixture Agent id");
    let base = json!({"kind": "launch", "cwd": home.path(), "agent_id": agent,
        "max_run_minutes": 60});
    let with_model = |name: &str| {
        let mut target = base.clone();
        target["model"] = json!({"providerId": PROVIDER, "modelId": name});
        target
    };
    let mut pinned = with_model("pinned");
    pinned["reasoning_effort"] = json!("high");
    let mut effort_only = base.clone();
    effort_only["reasoning_effort"] = json!("medium");
    let clock = testing::clock(home.path());
    let at = (clock.now() + jiff::SignedDuration::from_secs(3600))
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let due = at.parse().unwrap();
    let mut ids = Vec::new();
    for (name, target) in [
        ("pinned", pinned.clone()),
        ("profile", pinned.clone()),
        ("effort", effort_only.clone()),
        (
            "catalog",
            json!({"kind": "launch", "cwd": home.path(), "max_run_minutes": 60}),
        ),
        ("retired", with_model("retired")),
    ] {
        let saved = client
            .rpc(
                "schedule.save",
                json!({"job": {"name": name, "schedule": {"at": at},
                    "prompt": name, "target": target}}),
            )
            .await
            .unwrap();
        assert_eq!(saved["job"]["target"], target);
        ids.push(saved["job"]["id"].clone());
    }

    let before = client.rpc("schedule.list", json!({})).await.unwrap();
    let db = rusqlite::Connection::open(home.path().join("dimcode.sqlite")).unwrap();
    let stored = |db: &rusqlite::Connection| -> (i64, String) {
        db.query_row(
            "SELECT version, document FROM settings_documents WHERE source = 'user/schedule'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    };
    let before_db = stored(&db);
    let document: Value = serde_json::from_str(&before_db.1).unwrap();
    assert_eq!(document["format_version"], 2);
    assert!(
        document["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|job| job.get("model").is_none())
    );

    let mut incompatible = base.clone();
    incompatible["reasoning_effort"] = json!("high");
    for target in [incompatible, with_model("missing")] {
        let error = client
            .rpc(
                "schedule.save",
                json!({"job": {"id": ids[0], "target": target}, "revision": 1}),
            )
            .await
            .unwrap_err();
        assert_eq!(
            dim_client::app_error(&error),
            Some("schedule_invalid"),
            "{error}"
        );
    }
    assert_eq!(
        client.rpc("schedule.list", json!({})).await.unwrap(),
        before
    );
    assert_eq!(stored(&db), before_db);

    let mut replacement = pinned.clone();
    replacement["max_run_minutes"] = json!(30);
    for (revision, patch, target) in [
        (1, json!({"id": ids[0], "name": "keeps target"}), &pinned),
        (
            2,
            json!({"id": ids[0], "target": replacement}),
            &replacement,
        ),
        // Clearing both overrides before the due window restores the Agent profile's selection.
        (1, json!({"id": ids[1], "target": base}), &base),
    ] {
        let saved = client
            .rpc("schedule.save", json!({"job": patch, "revision": revision}))
            .await
            .unwrap();
        assert_eq!(&saved["job"]["target"], target);
    }
    let before_restart = client.rpc("schedule.list", json!({})).await.unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client) = start(home.path(), &model).await;
    assert_eq!(
        client.rpc("schedule.list", json!({})).await.unwrap(),
        before_restart
    );
    client
        .rpc(
            "provider.models.set_enabled",
            json!({"providerId": PROVIDER, "expectedVersion": 2,
                "modelIds": ["fixture", "profile", "pinned"]}),
        )
        .await
        .unwrap();
    clock.advance_to(due);
    for id in &ids[..4] {
        let run = settled(&mut client, id).await;
        assert_eq!(run["window"], at, "{run}");
        assert_eq!(run["state"], "delivered", "{run}");
    }
    let refusal = settled(&mut client, &ids[4]).await;
    assert_eq!(refusal["window"], at, "{refusal}");
    assert_eq!(refusal["state"], "failed", "{refusal}");
    assert_eq!(refusal["detail"], "failed", "{refusal}");
    assert!(refusal.get("session_id").is_none(), "{refusal}");
    let sessions: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM agent_sessions WHERE origin = 'automation'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(sessions, 4);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if model.requests.lock().unwrap().len() >= 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("all four launched Sessions invoke the provider");
    {
        let requests = model.requests.lock().unwrap();
        let mut selections = requests
            .iter()
            .map(|request| {
                assert_eq!(request.provider_id, PROVIDER);
                let effort = adopted_preferences(
                    request.config.as_ref().unwrap(),
                    ModelProtocol::OpenaiCompatible,
                )
                .unwrap()
                .reasoning_effort
                .unwrap();
                (request.model_id.as_str(), effort)
            })
            .collect::<Vec<_>>();
        selections.sort();
        assert_eq!(
            selections,
            [
                ("fixture", "low".into()),
                ("pinned", "high".into()),
                ("profile", "low".into()),
                ("profile", "medium".into()),
            ]
        );
    }
    // One-shot disablement writes the same Settings document as the following edits.
    wait_for_disabled_jobs(&mut client, ids.len()).await;
    for id in [&ids[0], &ids[2]] {
        let cleared = client
            .rpc("schedule.save", json!({"job": {"id": id, "target": base}}))
            .await
            .unwrap();
        assert_eq!(cleared["job"]["target"], base);
    }
    client
        .rpc("schedule.delete", json!({"job_id": ids[4]}))
        .await
        .unwrap();
    let document: Value = serde_json::from_str(&stored(&db).1).unwrap();
    assert!(document.get("format_version").is_none(), "{document}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
