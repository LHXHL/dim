#![allow(
    dead_code,
    reason = "shared by lib tests and scheduler_flow; each uses the helpers it needs"
)]
use dim_agent_capabilities::{defaults, history::HistoryRenderer, host::*};
use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionConfig};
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

#[derive(Default)]
pub struct Script {
    batches: Mutex<VecDeque<Vec<ToolCall>>>,
    requests: Mutex<Vec<Arc<ModelRequest>>>,
    held: Mutex<Option<String>>,
    release: tokio::sync::Notify,
}

impl Script {
    pub fn push(&self, calls: Vec<ToolCall>) {
        self.batches.lock().unwrap().push_back(calls);
    }
    pub fn texts(&self) -> String {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| format!("{request:?}"))
            .collect()
    }
    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    pub fn hold(&self, marker: &str) {
        *self.held.lock().unwrap() = Some(marker.to_owned());
    }
    pub fn release(&self) {
        *self.held.lock().unwrap() = None;
        self.release.notify_waiters();
    }
}

impl ModelDriver for Script {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let rendered = format!("{request:?}");
            self.requests.lock().unwrap().push(request);
            loop {
                let released = self.release.notified();
                let held = self
                    .held
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|marker| rendered.contains(marker.as_str()));
                if !held {
                    break;
                }
                tokio::select! {
                    _ = released => {}
                    _ = cancel.cancelled() => break,
                }
            }
            let id = format!("m{}", self.count());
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

pub fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    prepare_home(home.path());
    home
}

pub fn prepare_home(path: &Path) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir_all(path.join("scheduler")).unwrap();
}

pub use dim_agent_scheduler::testing::*;

pub async fn start(home: &Path, model: Arc<Script>) -> RunningServer {
    start_with(home, model, SessionConfig::default()).await
}

pub async fn start_held(
    home: &Path,
    model: Arc<Script>,
    hold: Arc<dim_app_server::PublicationHold>,
) -> RunningServer {
    start_configured(
        home,
        model,
        ServerConfig {
            publication_hold: Some(hold),
            ..Default::default()
        },
    )
    .await
}

static HOLDS: Mutex<Vec<(std::path::PathBuf, Arc<dim_agent_scheduler::testing::Holds>)>> =
    Mutex::new(Vec::new());

pub fn holds(home: &Path) -> Arc<dim_agent_scheduler::testing::Holds> {
    HOLDS
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(path, _)| path == home)
        .map(|(_, holds)| holds.clone())
        .expect("a server started for this home")
}

pub async fn start_with(home: &Path, model: Arc<Script>, defaults: SessionConfig) -> RunningServer {
    start_configured(
        home,
        model,
        ServerConfig {
            session_defaults: defaults,
            ..Default::default()
        },
    )
    .await
}

pub async fn start_configured(
    home: &Path,
    model: Arc<Script>,
    config: ServerConfig,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    serve_scheduler(home, builder, config).await
}

pub async fn serve_scheduler(
    home: &Path,
    mut builder: AgentBuilder,
    config: ServerConfig,
) -> RunningServer {
    let holds = Arc::new(dim_agent_scheduler::testing::Holds::default());
    HOLDS.lock().unwrap().push((home.to_owned(), holds.clone()));
    dim_agent_scheduler::install_with_testing(
        &mut builder,
        dim_agent_scheduler::SchedulerTexts::default(),
        dim_agent_scheduler::testing::TestingOptions {
            holds,
            clock: clock(home),
            signals: signals(home),
        },
    )
    .expect("the built-in texts are valid");
    serve(
        builder,
        ServerConfig {
            startup_timeout: Duration::from_secs(60),
            database_path: Some(home.join("dimcode.sqlite")),
            product_home: Some(home.to_owned()),
            unix_path: Some(home.join("native.sock")),
            ..config
        },
    )
    .await
    .unwrap()
}

pub async fn connect(server: &RunningServer) -> Client {
    let config = ConnectionConfig {
        endpoint: server.unix_path.clone().unwrap(),
        server: Server {
            program: std::env::current_exe().unwrap(),
            embedded: false,
        },
        profile: None,
        client_kind: "cli",
        client_name: "scheduler-test",
        protocol_version: 4,
    };
    let mut client = Client::connect(&config).await.unwrap();
    let created = client
        .rpc(
            "provider.create",
            json!({"providerId": "018ec73f-0000-7000-8000-000000000007", "displayName": "Fixture",
                "connection": {"driverKind": "openai-compatible", "baseUrl": "http://localhost/v1",
                    "auth": {"type": "anonymous"}},
                "models": [{"modelId": "fixture", "displayName": "Fixture", "status": "active",
                    "capabilities": dim_agent_types::CatalogCapabilities::with_limits(128_000, 16_384)}],
                "enabled": true}),
        )
        .await;
    if created.is_ok() {
        client
            .rpc(
                "provider.select",
                json!({"providerId": "018ec73f-0000-7000-8000-000000000007", "modelId": "fixture"}),
            )
            .await
            .unwrap();
    }
    client
}

pub fn call(id: &str, input: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "schedule".into(),
        input: input.as_object().unwrap().clone(),
    }
}

pub async fn wait_for_process_holds_to_clear(server: &RunningServer) {
    let activity = server
        .service::<dim_app_server::ProcessActivity>()
        .expect("App Server provides processActivity");
    tokio::time::timeout(Duration::from_secs(30), async {
        while activity.holds() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("process holds are released before idle shutdown");
}

pub async fn wait_for(description: &str, mut check: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {description}"));
}

pub async fn create_session(client: &mut Client, home: &Path, interactive: bool) -> String {
    create_session_with(client, home, &["schedule"], interactive).await
}

pub async fn create_session_with(
    client: &mut Client,
    home: &Path,
    tools: &[&str],
    interactive: bool,
) -> String {
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home,
                "tools": tools,
                "interactive": interactive,
                "permissionPolicy": {"preset": "full-access", "allowedTools": [], "disallowedTools": []}
            }),
        )
        .await
        .unwrap();
    created["sessionId"].as_str().unwrap().to_owned()
}

pub async fn run_where(
    client: &mut Client,
    job_id: &str,
    run_id: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let mut last = String::from("the run is not in the history yet");
    let waited = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let history: Value = client
                .typed("schedule.history", json!({"job_id": job_id}))
                .await
                .unwrap();
            match history["runs"]
                .as_array()
                .and_then(|runs| runs.iter().find(|run| run["run_id"] == run_id))
            {
                Some(run) if done(run) => return run.clone(),
                Some(run) => last = format!("its state is {}", run["state"]),
                None => {
                    last = format!(
                        "it is not among the {} runs of the job",
                        history["runs"].as_array().map(Vec::len).unwrap_or(0)
                    )
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    waited.unwrap_or_else(|_| {
        panic!("run {run_id} of job {job_id} never reached the expected state: {last}")
    })
}

pub async fn settled(client: &mut Client, job_id: &str, run_id: &str) -> Value {
    run_where(client, job_id, run_id, |run| {
        run["state"] != json!("delivering")
    })
    .await
}

pub fn stored_records(home: &Path, kind: &str) -> Vec<Value> {
    let db = rusqlite::Connection::open(home.join("dimcode.sqlite")).unwrap();
    db.prepare(
        "SELECT body FROM plugin_records WHERE store='scheduler' AND key GLOB ?1 ORDER BY rowid",
    )
    .unwrap()
    .query_map([format!("{kind}[/#]*")], |row| row.get::<_, String>(0))
    .unwrap()
    .map(|body| {
        let mut value: Value = serde_json::from_str(&body.unwrap()).unwrap();
        if kind == "loop" {
            value["record"].take()
        } else {
            value
        }
    })
    .collect()
}

pub fn stored_runs(home: &Path) -> Vec<Value> {
    stored_records(home, "run")
}

pub fn edit_runs(home: &Path, change: impl FnOnce(&mut Vec<Value>)) {
    edit_records(home, "run", change)
}

pub fn edit_records(home: &Path, kind: &str, change: impl FnOnce(&mut Vec<Value>)) {
    let mut db = rusqlite::Connection::open(home.join("dimcode.sqlite")).unwrap();
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let mut rows = stored_records(home, kind);
    change(&mut rows);
    let updated = tx
        .execute(
            "UPDATE plugin_records SET revision=revision+1 WHERE store='scheduler' AND key=''",
            [],
        )
        .unwrap();
    if updated == 0 {
        let text = json!({"version":1,format!("{kind}s"):rows}).to_string();
        std::fs::write(
            home.join(format!("scheduler/{kind}s.json")),
            json!({"version":1,"text":text}).to_string(),
        )
        .unwrap();
        return;
    }
    tx.execute(
        "DELETE FROM plugin_records WHERE store='scheduler' AND key GLOB ?1",
        [format!("{kind}[/#]*")],
    )
    .unwrap();
    let mut windows = std::collections::BTreeMap::new();
    for row in rows {
        if kind == "run" && row["window"] != "manual" {
            let job = row["job_id"].as_str().unwrap().to_owned();
            let at = row["window"].as_str().unwrap().to_owned();
            let last = windows.entry(job).or_insert(String::new());
            if at > *last {
                *last = at;
            }
        }
        let key = dim_agent_capabilities::file_storage::plugin_records::record_key(
            kind,
            row[format!("{kind}_id")].as_str().unwrap(),
        );
        let body = if kind == "loop" {
            json!({"record":row,"claim":null})
        } else {
            row
        };
        tx.execute("INSERT INTO plugin_records SELECT store,?1,revision,?2 FROM plugin_records WHERE store='scheduler' AND key=''",[key,body.to_string()]).unwrap();
    }
    for (job, at) in windows {
        let key = dim_agent_capabilities::file_storage::plugin_records::record_key("window", &job);
        tx.execute("INSERT OR REPLACE INTO plugin_records SELECT store,?1,revision,?2 FROM plugin_records WHERE store='scheduler' AND key=''",[key,json!({"job":job,"at":at}).to_string()]).unwrap();
    }
    tx.commit().unwrap();
}

pub async fn refresh(server: &RunningServer) {
    dim_agent_scheduler::testing::refresh(
        &server
            .service::<dim_agent_scheduler::ScheduleJobs>()
            .unwrap(),
    )
    .await;
}
pub fn legacy_jobs(home: &Path, document: Value) {
    let db = rusqlite::Connection::open(home.join("dimcode.sqlite")).unwrap();
    db.execute("DELETE FROM plugin_records WHERE store='scheduler'", [])
        .unwrap();
    db.execute(
        "UPDATE settings_documents SET document=?1 WHERE source='user/schedule'",
        [document.to_string()],
    )
    .unwrap();
}

pub const STORED_JOBS:&str="WITH jobs AS (SELECT revision,body FROM plugin_records WHERE store='scheduler' AND key GLOB 'job[/#]*' ORDER BY rowid),
 config AS (SELECT revision,body FROM plugin_records WHERE store='scheduler' AND key='config')
 SELECT max(config.revision,coalesce((SELECT max(revision) FROM jobs),0)),
 json_patch(json_object('jobs',json((SELECT json_group_array(json(body)) FROM jobs)),'max_concurrent_runs',json_extract(config.body,'$.max_concurrent_runs')),
 CASE WHEN EXISTS (SELECT 1 FROM jobs WHERE json_extract(body,'$.target.model') IS NOT NULL OR json_extract(body,'$.target.reasoning_effort') IS NOT NULL) THEN '{\"format_version\":2}' ELSE '{}' END),
 (SELECT json_group_array(json_array(key,revision,body) ORDER BY key) FROM plugin_records WHERE store='scheduler' AND (key='config' OR key GLOB 'job[/#]*')) FROM config";
