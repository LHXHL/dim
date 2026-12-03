use dim_agent_capabilities::defaults;
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_agent_scheduler::{JobRequest, JobWriteRequest, Loops, ScheduleJobs};
use dim_app_server::{RunningServer, ServerConfig, serve};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, TypeKey};
use rutis_bridge::session::{Connection, Dispatch, Endpoint, HostDispatch, Reply, Value, host_key};
use serde_json::json;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

struct Probe(Arc<OnceLock<Ctx>>);

impl DynPlugin for Probe {
    fn name(&self) -> &str {
        "scheduler-face-probe"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            host_key("sessions").erase(),
            host_key("scheduleJobs").erase(),
            TypeKey::of::<ScheduleJobs>(),
            TypeKey::of::<dim_app_server::plugin_files::PluginFiles>(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            self.0.set(ctx.clone()).ok();
            Ok(Effect::Done)
        })
    }
}

struct Faces(Ctx);

impl Dispatch for Faces {
    fn invoke(&self, _: &Connection, target: &str, method: &str, args: Value) -> Reply {
        self.0
            .require_at::<dyn HostDispatch>(&host_key(target))
            .unwrap()
            .invoke(method, args)
    }
}

struct Rig {
    _home: tempfile::TempDir,
    server: RunningServer,
    ctx: Ctx,
    host: Connection,
    client: Connection,
}

impl Rig {
    async fn start() -> Self {
        let home = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            home.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        std::fs::create_dir_all(home.path().join("scheduler")).unwrap();
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::install(&mut builder);
        defaults::mock_hosts(&mut builder);
        dim_agent_scheduler::install_with_testing(
            &mut builder,
            dim_agent_scheduler::SchedulerTexts::default(),
            dim_agent_scheduler::testing::TestingOptions {
                holds: Arc::new(dim_agent_scheduler::testing::Holds::default()),
                clock: dim_agent_scheduler::testing::clock(home.path()),
                signals: dim_agent_scheduler::testing::signals(home.path()),
            },
        )
        .unwrap();
        let observed = Arc::new(OnceLock::new());
        let probe = observed.clone();
        builder.plugin(move |_| Ok(Box::new(Probe(probe.clone())) as Box<dyn DynPlugin>));
        let server = serve(
            builder,
            ServerConfig {
                startup_timeout: Duration::from_secs(60),
                database_path: Some(home.path().join("dimcode.sqlite")),
                product_home: Some(home.path().to_owned()),
                unix_path: Some(home.path().join("native.sock")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let ctx = observed
            .get()
            .expect("the probe depends on both faces")
            .clone();
        let (a, b) = rutis_bridge::memory::pair();
        let host = Connection::open(
            a,
            Arc::new(Faces(ctx.clone())),
            Endpoint::rust(rutis_bridge::channel::PeerId::new("scheduler-host").unwrap()),
        )
        .unwrap();
        let client = Connection::open(
            b,
            Arc::new(Faces(ctx.clone())),
            Endpoint::rust(rutis_bridge::channel::PeerId::new("scheduler-client").unwrap()),
        )
        .unwrap();
        client.ready().await.unwrap();
        Self {
            _home: home,
            server,
            ctx,
            host,
            client,
        }
    }

    async fn call(
        &self,
        face: &str,
        method: &str,
        request: serde_json::Value,
    ) -> serde_json::Value {
        tokio::time::timeout(
            Duration::from_secs(30),
            self.client
                .invoke_settled(face, method, Value::List(vec![request.into()]))
                .unwrap(),
        )
        .await
        .unwrap()
        .unwrap()
        .json()
        .unwrap()
    }

    /// One owner refusal's code, as the binding reports it.
    async fn failure(&self, face: &str, method: &str, request: serde_json::Value) -> String {
        let error = tokio::time::timeout(
            Duration::from_secs(30),
            self.client
                .invoke_settled(face, method, Value::List(vec![request.into()]))
                .unwrap(),
        )
        .await
        .unwrap()
        .expect_err("the operation is refused");
        error
            .code()
            .expect("the owner's code crosses the bridge")
            .to_owned()
    }

    fn require_jobs(&self) -> Arc<ScheduleJobs> {
        self.ctx.require::<ScheduleJobs>().unwrap()
    }

    async fn close(self) {
        self.client.close(rutis_bridge::session::Error::Transport(
            "test complete".into(),
        ));
        self.host.closed().await;
        self.server.shutdown();
        self.server.join().await.unwrap();
    }
}

/// The `scheduleJobs` face answers the same records and errors as the native
/// operations across a bridge: the eight job operations, one call each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_schedule_jobs_face_answers_the_native_operations_over_a_bridge() {
    let rig = Rig::start().await;
    assert!(
        rig.ctx
            .get_at::<dyn HostDispatch>(&host_key("wakeups"))
            .is_none(),
        "the wakeups face is gone"
    );
    assert!(
        rig.ctx
            .get_at::<dyn HostDispatch>(&host_key("loops"))
            .is_none(),
        "the loops face is gone"
    );
    let caller = json!({"sessionId":"saved-session", "branchId":"other"});
    let created = rig
        .call(
            "scheduleJobs",
            "create",
            json!({"caller":caller, "name":"bridge job",
                "schedule":{"at":"2030-01-01T00:00:00Z"}, "prompt":"check it"}),
        )
        .await;
    let id = created["job"]["id"].as_str().unwrap().to_owned();

    let wire = rig.call("scheduleJobs", "get", json!({"jobId":id})).await;
    let native = rig
        .ctx
        .require::<ScheduleJobs>()
        .unwrap()
        .get(JobRequest { job_id: id.clone() })
        .await
        .unwrap();
    assert_eq!(wire, native);
    assert_eq!(wire["job"]["target"]["session_id"], "saved-session");

    let listed = rig.call("scheduleJobs", "list", json!({})).await;
    assert_eq!(listed["jobs"].as_array().unwrap().len(), 1, "{listed}");

    let disabled = rig
        .call(
            "scheduleJobs",
            "setEnabled",
            json!({"jobId":id, "enabled":false}),
        )
        .await;
    assert_eq!(disabled["job"]["enabled"], json!(false), "{disabled}");

    let run = rig
        .call("scheduleJobs", "runNow", json!({"jobId":id}))
        .await;
    assert!(run["run_id"].is_string(), "{run}");

    let history = rig
        .call("scheduleJobs", "history", json!({"jobId":id}))
        .await;
    assert_eq!(history["runs"].as_array().unwrap().len(), 1, "{history}");

    let removed = rig
        .call("scheduleJobs", "delete", json!({"jobId":id}))
        .await;
    assert_eq!(removed["job_id"], json!(id), "{removed}");

    let refused = rig
        .failure(
            "scheduleJobs",
            "update",
            json!({"jobId":"missing", "name":"gone"}),
        )
        .await;
    let native = rig
        .require_jobs()
        .update(JobWriteRequest {
            caller: None,
            job_id: Some("missing".into()),
            revision: None,
            name: Some("gone".into()),
            schedule: None,
            prompt: None,
            input_mode: None,
            target: None,
            enabled: None,
        })
        .await
        .err()
        .unwrap();
    assert_eq!(
        refused, native.code,
        "a failed call answers the owner's code"
    );
    rig.close().await;
}

/// The loop records have no catalog name: only this feature's Session part
/// calls them, and `session.loop.*` is the client transport (design §12.6).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_loops_have_no_face_of_their_own() {
    let rig = Rig::start().await;
    assert!(
        rig.ctx
            .get_at::<dyn HostDispatch>(&host_key("loops"))
            .is_none(),
        "no loops dispatcher is provided"
    );
    assert!(
        rig.server.service::<Loops>().is_some(),
        "the owner's Rust operations stay reachable in process"
    );
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_process_call_by_id_reaches_a_live_session_and_names_the_reason_it_cannot() {
    let rig = Rig::start().await;
    let session = rig
        .server
        .agent()
        .expect("the product profile has an Agent")
        .create_session(
            dim_agent_runtime::SessionConfig {
                cwd: rig._home.path().to_string_lossy().into_owned(),
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .unwrap();
    let id = session.id().to_owned();
    let face = rig
        .call(
            "sessions",
            "call",
            json!({"sessionId": id, "service": "sessionLoader", "method": "remove", "args": [{"instanceId": 0}]}),
        )
        .await;
    assert_eq!(
        face["ok"], true,
        "a Session-scope face answers through Agents: {face}"
    );
    // The line's head may advance between the two reads (a fact publishes in
    // between), so the routed answer must lie in the window the two direct
    // reads bound, not equal one of them.
    let before = session.sequence("main").unwrap();
    let line = rig
        .call(
            "sessions",
            "call",
            json!({"sessionId": id, "lineId": "main", "service": "timeline", "method": "sequence"}),
        )
        .await;
    let after = session.sequence("main").unwrap();
    let routed = line["value"].as_u64().unwrap_or_else(|| panic!("{line}"));
    assert!(
        (before..=after).contains(&routed),
        "the routed head {routed} lies between {before} and {after}: {line}"
    );
    let unknown = rig
        .call(
            "sessions",
            "call",
            json!({"sessionId": "absent", "service": "sessionLoader", "method": "remove", "args": [{"instanceId": 0}]}),
        )
        .await;
    assert_eq!(unknown["error"]["code"], "no_session", "{unknown}");
    let missing = rig
        .call(
            "sessions",
            "call",
            json!({"sessionId": id, "lineId": "absent", "service": "timeline", "method": "sequence"}),
        )
        .await;
    assert_eq!(missing["error"]["code"], "no_line", "{missing}");
    // A Session that closed itself keeps stored rows Agents cannot load, which
    // is `session_unavailable`; a deleted one is `no_session`.
    session.close().await.unwrap();
    let closed = rig
        .call(
            "sessions",
            "call",
            json!({"sessionId": id, "service": "sessionLoader", "method": "remove", "args": [{"instanceId": 0}]}),
        )
        .await;
    assert_eq!(closed["error"]["code"], "session_unavailable", "{closed}");
    let deleted = rig
        .call("sessions", "delete", json!({"sessionId": id}))
        .await;
    assert_eq!(deleted["ok"], true, "{deleted}");
    let gone = rig
        .call(
            "sessions",
            "call",
            json!({"sessionId": id, "service": "sessionLoader", "method": "remove", "args": [{"instanceId": 0}]}),
        )
        .await;
    assert_eq!(gone["error"]["code"], "no_session", "{gone}");
    rig.close().await;
}
