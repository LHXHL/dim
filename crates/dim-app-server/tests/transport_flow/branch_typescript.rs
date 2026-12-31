use super::*;
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::Timeline;
use dim_agent_runtime::testing::branch_events;
use dim_app_server::plugin_manager::session_typescript::SessionTypeScriptConfig;
use std::{path::PathBuf, sync::atomic::AtomicBool};
use tokio::sync::Notify;

fn branch_part() -> SessionTypeScriptConfig {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    SessionTypeScriptConfig {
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
            "id": "branch-part",
            "name": root.join("runtime/fixtures/branch-part.ts"),
            "provides": {},
            "config": {},
        })],
    }
}

pub(super) async fn marked(
    agent: &dim_agent_runtime::Agent,
    session: &str,
    branch: &str,
    prefix: &str,
) -> String {
    let session = agent.get_session(session).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for event in branch_events(&session, branch, ..).await.unwrap() {
                if let EventKind::InputMessage(data) = &event.kind {
                    for block in &data.blocks {
                        let dim_agent_types::InputBlock::Raw { text, .. } = block;
                        if text.starts_with(prefix) {
                            return text.clone();
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the branch part writes its marker")
}
pub(super) async fn count(
    agent: &dim_agent_runtime::Agent,
    session: &str,
    branch: &str,
    prefix: &str,
) -> usize {
    branch_events(&agent.get_session(session).unwrap(), branch, ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(&event.kind, EventKind::InputMessage(data)
            if data.blocks.iter().any(|block| matches!(block,
                dim_agent_types::InputBlock::Raw { text, .. } if text.starts_with(prefix))))
        })
        .count()
}

async fn assert_line_state(
    agent: &dim_agent_runtime::Agent,
    session: &str,
    branch: &str,
    marker: &str,
) {
    let session = agent.get_session(session).unwrap();
    let line = session
        .line(branch)
        .and_then(|owner| owner.service::<dim_agent_capabilities::timeline_tree::BranchLine>())
        .unwrap();
    let view = line.view().await.unwrap();
    let state: serde_json::Value =
        serde_json::from_str(marker.split_once("/>").unwrap().1).unwrap();
    assert_eq!(
        state,
        json!({
            "resolved": [view.role, view.parent], "ending": view.ending, "cursor": view.cursors.get("main").copied(),
        })
    );
    assert_eq!(
        state["resolved"][0],
        if branch == "main" { "main" } else { "host" }
    );
    assert_eq!(
        state["resolved"][1],
        if branch == "main" {
            json!(null)
        } else {
            json!("main")
        }
    );
    assert_eq!(state["ending"], false);
    assert_eq!(state["cursor"], serde_json::Value::Null);
}

pub(super) async fn launch_stored(
    config: ServerConfig,
) -> (RunningServer, dim_agent_runtime::Agent) {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    let server = serve(builder, config).await.unwrap();
    let agent = server.agent().unwrap();
    (server, agent)
}

async fn loaded(server: &RunningServer, part: &str, expected: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let rows: Vec<_> = server
                .diagnostics()
                .plugins
                .into_iter()
                .filter(|row| row.name == part)
                .collect();
            if rows.len() == expected
                && rows
                    .iter()
                    .all(|row| row.state == rutis::host::FiberState::Active)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let rows: Vec<_> = server
            .diagnostics()
            .plugins
            .into_iter()
            .filter(|row| row.name == part)
            .map(|row| (row.state, row.error))
            .collect();
        panic!("{expected} Active copies of {part}: {rows:?}")
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_branch_typescript_part_follows_events_and_writes_input() {
    let home = std::env::temp_dir().join(format!(
        "dm-c5-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let config = ServerConfig {
        unix_path: Some(home.join("server.sock")),
        database_path: Some(home.join("sessions.sqlite")),
        session_typescript: Some(branch_part()),
        ..Default::default()
    };
    let (server, agent) = launch_stored(config.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut sessions = Vec::new();
    for text in ["first", "second"] {
        let created = client.rpc("session.create", create(json!([]))).await;
        assert_ok(&created);
        let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
        loaded(&server, "BranchPartFixture", sessions.len() + 1).await;
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":session,"branchId":"main","text":text}),
                )
                .await,
        );
        sessions.push(session);
    }
    for session in &sessions {
        let marker = marked(&agent, session, "main", "<c5-marker").await;
        assert!(marker.contains(r#"branch="main""#), "{marker}");
        assert_line_state(&agent, session, "main", &marker).await;
        let seen = marker
            .split(r#"seen=""#)
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap();
        let input = seen.find("input/message").expect(seen);
        let start = seen.find("turn/start").expect(seen);
        let end = seen.find("turn/end").expect(seen);
        assert!(input < start && start < end, "{seen}");
        assert_ok(
            &client
                .rpc(
                    "session.idle",
                    json!({"sessionId":session,"branchId":"main"}),
                )
                .await,
        );
        assert_eq!(count(&agent, session, "main", "<c5-marker").await, 1);
        assert_eq!(count(&agent, session, "main", "<c5-rebuilt").await, 0);
    }

    let parent = agent.get_session(&sessions[0]).unwrap();
    let child = parent
        .branch(
            "main".into(),
            parent.sequence("main").unwrap(),
            dim_agent_runtime::BranchOptions {
                prompt: "child branch input".into(),
                source: dim_agent_types::BranchSource::Host {
                    operation_id: "c5-child".into(),
                },
                title: None,
            },
        )
        .await
        .unwrap();
    loaded(&server, "BranchPartFixture", 3).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sessions[0],"branchId":child,"text":"live child input"}),
            )
            .await,
    );
    let marker = marked(&agent, &sessions[0], &child, "<c5-marker").await;
    assert!(marker.contains(&format!(r#"branch="{child}""#)), "{marker}");
    assert_line_state(&agent, &sessions[0], &child, &marker).await;
    parent.idle(&child).await.unwrap();
    assert_eq!(count(&agent, &sessions[0], &child, "<c5-marker").await, 1);
    assert_eq!(count(&agent, &sessions[0], &child, "<c5-rebuilt").await, 0);
    assert_eq!(count(&agent, &sessions[0], "main", "<c5-marker").await, 1);
    let findings = agent.check_assembly().unwrap();
    assert!(findings.is_empty(), "{findings:?}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_stored(config).await;
    let mut client = Client::new_version(&server, false, 3).await;
    for (session, branch, parts) in [
        (&sessions[0], "main", 2),
        (&sessions[1], "main", 3),
        (&sessions[0], child.as_str(), 3),
    ] {
        assert_ok(
            &client
                .rpc(
                    "session.idle",
                    json!({"sessionId":session,"branchId":branch}),
                )
                .await,
        );
        loaded(&server, "BranchPartFixture", parts).await;
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":session,"branchId":branch,"text":"again"}),
                )
                .await,
        );
        let rebuilt = marked(&agent, session, branch, "<c5-rebuilt").await;
        assert!(!rebuilt.contains(r#"from="0""#), "{rebuilt}");
        assert_line_state(&agent, session, branch, &rebuilt).await;
        assert_eq!(count(&agent, session, branch, "<c5-marker").await, 1);
        assert_eq!(count(&agent, session, branch, "<c5-rebuilt").await, 1);
    }
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

#[derive(Default)]
struct BuildHold {
    armed: AtomicBool,
    release: Notify,
}
struct HoldBuild(Arc<BuildHold>, rutis::host::Key<Timeline>);
impl HoldBuild {
    fn new(names: &dim_agent_runtime::Names<'_>, a0: Arc<BuildHold>) -> rutis::Result<Self> {
        Ok(Self(a0, names.key()?))
    }
}
impl rutis::host::DynPlugin for HoldBuild {
    fn name(&self) -> &str {
        "test.hold-branch-build"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.1.erase()]
    }
    fn apply<'a>(
        &'a self,
        _: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            if self.0.armed.load(Ordering::SeqCst) {
                self.0.release.notified().await;
            }
            Ok(rutis::host::Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_branch_typescript_create_takes_explicit_cancellation() {
    let hold = Arc::new(BuildHold::default());
    let mut config = branch_part();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    config.rows = vec![json!({
        "id": "tree-create",
        "name": root.join("runtime/fixtures/tree-create.ts"),
        "provides": {},
        "config": {},
    })];
    let plugin_hold = hold.clone();
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            session_typescript: Some(config),
            ..Default::default()
        },
        move |builder| {
            builder.require_feature(
                Feature::new("test.hold-branch-build")
                    .branch("test.hold-branch-build", move |names| {
                        Ok(Box::new(HoldBuild::new(names, plugin_hold.clone())?))
                    }),
            );
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let at = session.sequence("main").unwrap();
    let probe = |cancel: bool| json!({"sessionId":id,"at":at,"cancel":cancel});

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let listed = client.rpc("session.methods", json!({"sessionId":id})).await;
            assert_ok(&listed);
            if listed["result"]["methods"]
                .as_array()
                .unwrap()
                .iter()
                .any(|method| method["name"] == "session.treeprobe.create")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("tree-create fixture publishes its method");

    let kept = client.rpc("session.treeprobe.create", probe(false)).await;
    let child = kept["result"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{kept}"))
        .to_owned();
    assert!(session.branches().iter().any(|branch| branch.id == child));

    hold.armed.store(true, Ordering::SeqCst);
    let cancelled = client.rpc("session.treeprobe.create", probe(true)).await;
    hold.armed.store(false, Ordering::SeqCst);
    hold.release.notify_one();
    assert_eq!(cancelled["result"]["error"], "Cancelled", "{cancelled}");
    session.idle("main").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let events = branch_events(&session, "main", ..).await.unwrap();
            let anchors = events
                .iter()
                .filter(|event| matches!(&event.kind, EventKind::BranchCreate(_)))
                .count();
            let failed = events
                .iter()
                .filter(|event| matches!(&event.kind, EventKind::BranchCreateFailed(_)))
                .count();
            if session.branches().len() - 1 + failed == anchors {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("every creation anchor settles");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_branch_typescript_writes_and_follows_extension_events() {
    let home = std::env::temp_dir().join(format!(
        "dm-ext-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let mut part = branch_part();
    part.rows = vec![json!({
        "id": "extension-events",
        "name": root.join("runtime/fixtures/extension-events.ts"),
        "provides": {},
        "config": {},
    })];
    let config = ServerConfig {
        unix_path: Some(home.join("server.sock")),
        database_path: Some(home.join("sessions.sqlite")),
        session_typescript: Some(part),
        ..Default::default()
    };
    let extensions = |events: &[Arc<dim_agent_types::AgentEvent>]| {
        events
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::Extension(extension) => Some(extension.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let (server, agent) = launch_stored(config.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    loaded(&server, "ExtensionEventsFixture", 1).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"first"}),
            )
            .await,
    );
    let seen = marked(&agent, &id, "main", "<ext-seen").await;
    assert!(seen.contains(r#"key="fixture/turn-seen""#), "{seen}");
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let session = agent.get_session(&id).unwrap();
    let local = branch_events(&session, "main", ..).await.unwrap();
    let written = extensions(&local);
    let [boundary, fixture] = written.as_slice() else {
        panic!("expected two extension events, got {written:?}");
    };
    assert_eq!(boundary.key(), "host-config/created");
    assert_eq!(boundary.data(), &json!({"appendBytes": null}));
    assert_eq!(fixture.key(), "fixture/turn-seen");
    assert_eq!(
        (written[1].domain(), written[1].name()),
        ("fixture", "turn-seen")
    );
    let close = written[1].data()["close"].as_str().unwrap();
    assert!(close.starts_with("rejected"), "{close}");
    let malformed = written[1].data()["malformed"].as_str().unwrap();
    assert!(
        malformed.contains("unknown variant `forged`"),
        "{malformed}"
    );
    assert!(local.iter().all(|event| event.kind.key() != "input/forged"));
    let keys = local
        .iter()
        .filter(|event| {
            !matches!(&event.kind, EventKind::InputMessage(data) if data.effective_mode() == dim_agent_types::InputMode::Append)
                && !matches!(&event.kind, EventKind::InputApplied(data) if data.mode == Some(dim_agent_types::InputMode::Append))
        })
        .map(|event| event.kind.key())
        .collect::<Vec<_>>();
    let occurrences = |key: &str| keys.iter().filter(|other| **other == key).count();
    assert_eq!(
        [
            occurrences("input/message"),
            occurrences("input/applied"),
            occurrences("turn/start")
        ],
        [2, 2, 2],
        "{keys:?}"
    );
    assert!(
        !client
            .notices
            .iter()
            .any(|notice| notice["method"] == "session.event"
                && notice["params"]["event"]["type"] == "fixture"),
        "{:?}",
        client.notices
    );
    assert_eq!(count(&agent, &id, "main", "<ext-rebuilt").await, 0);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_stored(config).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    loaded(&server, "ExtensionEventsFixture", 1).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"again"}),
            )
            .await,
    );
    let rebuilt = marked(&agent, &id, "main", "<ext-rebuilt").await;
    assert!(rebuilt.contains(r#"appended="true""#), "{rebuilt}");
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let local = branch_events(&agent.get_session(&id).unwrap(), "main", ..)
        .await
        .unwrap();
    assert_eq!(extensions(&local), written);
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_session_fault_is_observed_and_closes_the_native_session() {
    let receipt = std::env::temp_dir().join(format!("dim-fault-{}", uuid::Uuid::new_v4()));
    let mut parts = branch_part();
    parts.rows = vec![json!({
        "id": "session-fault",
        "name": parts.anchor.parent().unwrap().join("fixtures/session-fault.ts"),
        "provides": {}, "config": {"receipt": receipt},
    })];
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            session_typescript: Some(parts),
            ..Default::default()
        },
        |builder| {
            builder.require_part("SessionFaultFixture");
        },
    )
    .await;
    let error = match agent
        .create_session(Default::default(), Default::default())
        .await
    {
        Ok(session) => session.close().await.unwrap_err(),
        Err(error) => error,
    };
    assert!(error.to_string().contains("fixture storage"), "{error}");
    let stored: Value = serde_json::from_slice(&std::fs::read(&receipt).unwrap()).unwrap();
    assert_eq!(stored, json!({"storage": "fixture storage"}));
    std::fs::remove_file(receipt).unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

struct FixtureInstance;
impl rutis::Plugin for FixtureInstance {
    type Deps = ();
    fn name(&self) -> &str {
        "FixtureInstance"
    }
    async fn apply(&self, _: &rutis::Ctx, (): ()) -> rutis::Result {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_session_loader_creates_and_removes_only_its_own_instance() {
    let mut parts = branch_part();
    parts.rows = vec![json!({
        "id": "session-loader",
        "name": parts.anchor.parent().unwrap().join("fixtures/session-loader.ts"),
        "provides": {},
    })];
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            session_typescript: Some(parts),
            ..Default::default()
        },
        |builder| {
            builder.session_extension_part::<dim_agent_runtime::SessionInstanceDefinition>(
                "FixtureInstances",
                "FixtureInstance",
                |_, definition| {
                    if definition.definition_id != "fixture-content"
                        || definition.instance_data != json!({"body":"content"})
                    {
                        return Err(rutis::Error::msg("unexpected instance definition"));
                    }
                    Ok(Box::new(FixtureInstance))
                },
            );
            builder.require_part("SessionLoaderFixture");
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let first = super::session_typescript::new_session(&mut client, json!([])).await;
    let second = super::session_typescript::new_session(&mut client, json!([])).await;
    let leaves = || {
        agent
            .diagnostics()
            .unwrap()
            .plugins
            .into_iter()
            .filter(|plugin| {
                plugin.name == "FixtureInstance" && plugin.state == rutis::host::FiberState::Active
            })
            .count()
    };
    let before = leaves();
    let refused = client
        .rpc(
            "session.loaderfixture.create",
            json!({"sessionId": first, "group":"session"}),
        )
        .await;
    assert!(
        refused["error"]
            .to_string()
            .contains("outside the loader scope"),
        "{refused}"
    );
    assert_eq!(leaves(), before);
    let reply = client
        .rpc("session.loaderfixture.create", json!({"sessionId": first}))
        .await;
    assert_ok(&reply);
    let id = reply["result"]["instanceId"].as_u64().unwrap();
    assert_eq!(leaves(), before + 1);
    for (session, expected) in [(second, before + 1), (first, before)] {
        assert_ok(
            &client
                .rpc(
                    "session.loaderfixture.remove",
                    json!({"sessionId":session,"instanceId":id}),
                )
                .await,
        );
        assert_eq!(leaves(), expected);
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_branch_typescript_permission_advise_admit_decision_and_approval_admit() {
    use dim_agent_capabilities::{
        permission::approval::{AdmitRequest, Approval, DecideRequest},
        permission::{AdmitDecisionRequest, Decision, DecisionError, DecisionRequest, Permission},
    };
    let home = std::env::temp_dir().join(format!(
        "dm-perm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let plugin_dir = std::env::temp_dir().join(format!(
        "dm-perm-plugin-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let sdk = std::env::var("DIM_TEST_RUTIS_SDK").expect("DIM_TEST_RUTIS_SDK");
    let plugin_path = plugin_dir.join("permission-advisor.ts");
    std::fs::write(
        &plugin_path,
        format!(
            r#"import {{ definePlugin }} from {sdk:?}
const part = definePlugin({{
  name: 'PermissionAdvisorFixture',
  provides: {{}},
  inject: ['permission', 'approval'],
  async apply(ctx: any) {{
    const permission = ctx.use('permission')
    await permission.advise('ts-advisor', async (req: any) => ({{
      advice: 'ask',
      reason: `ts-advisor:${{req.call.name}}`,
    }}))
  }},
}})
export default definePlugin({{
  name: 'PermissionAdvisorFixture',
  inject: ['partRegistry'],
  async apply(ctx: any) {{
    await ctx.use('partRegistry').registerDefinition('branch', 'PermissionAdvisorFixture', part)
  }},
}})
"#
        ),
    )
    .unwrap();
    let mut part = branch_part();
    part.rows = vec![json!({
        "id": "permission-advisor",
        "name": plugin_path,
        "provides": {},
        "config": {},
    })];
    let config = ServerConfig {
        unix_path: Some(home.join("server.sock")),
        database_path: Some(home.join("sessions.sqlite")),
        session_typescript: Some(part),
        ..Default::default()
    };
    let (server, agent) = launch_stored(config).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    loaded(&server, "PermissionAdvisorFixture", 1).await;

    let session = agent.get_session(&id).unwrap();
    let permission = session
        .line("main")
        .and_then(|owner| owner.service::<Permission>())
        .unwrap();
    let approval = session
        .line("main")
        .and_then(|owner| owner.service::<Approval>())
        .unwrap();
    permission
        .update(
            0,
            dim_agent_types::PermissionPolicy {
                preset: dim_agent_types::PermissionPreset::FullAccess,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let never = || -> dim_agent_capabilities::host::CancelledFn {
        std::sync::Arc::new(|| Box::pin(std::future::pending()))
    };
    let call = dim_agent_types::ApprovalCallData {
        name: "echo".into(),
        input: Default::default(),
    };
    let source = dim_agent_types::ApprovalSource::Host {
        operation_id: "ts-bridge".into(),
    };
    assert_eq!(
        permission
            .decide(
                DecisionRequest {
                    call: call.clone(),
                    risk: None,
                },
                never(),
            )
            .await
            .unwrap(),
        Decision::Allow
    );
    let reply = permission
        .admit_decision(
            AdmitDecisionRequest {
                call: call.clone(),
                risk: None,
                source: source.clone(),
            },
            never(),
        )
        .await
        .unwrap();
    assert_eq!(
        reply.decision,
        Decision::Ask {
            reason: "ts-advisor:echo".into(),
        }
    );
    assert!(reply.advisor_approval);

    let admitted = tokio::spawn({
        let approval = approval.clone();
        let call = call.clone();
        let source = source.clone();
        async move {
            approval
                .admit(AdmitRequest::new(call, source, None), never())
                .await
        }
    });
    let pending = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let pending = approval.pending();
            if let Some(item) = pending.into_iter().next() {
                return item;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("TS advisor asked for approval");
    assert_eq!(pending.reason, "ts-advisor:echo");
    approval
        .decide(DecideRequest::new(
            pending.approval_id,
            dim_agent_types::ApprovalDecision::Allow,
        ))
        .await
        .unwrap();
    admitted.await.unwrap().unwrap();

    session.close().await.unwrap();
    assert_eq!(
        permission
            .decide(
                DecisionRequest {
                    call: call.clone(),
                    risk: None,
                },
                never(),
            )
            .await,
        Err(DecisionError::Closed)
    );
    assert_eq!(
        permission
            .admit_decision(
                AdmitDecisionRequest {
                    call,
                    risk: None,
                    source,
                },
                never(),
            )
            .await,
        Err(DecisionError::Closed)
    );
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_branch_typescript_agent_loop_and_model_provider_faces_cross_the_bridge() {
    let home = std::env::temp_dir().join(format!(
        "dm-loop-prov-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let plugin_dir = std::env::temp_dir().join(format!(
        "dm-loop-prov-plugin-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let sdk = std::env::var("DIM_TEST_RUTIS_SDK").expect("DIM_TEST_RUTIS_SDK");
    let plugin_path = plugin_dir.join("loop-provider-probe.ts");
    std::fs::write(
        &plugin_path,
        format!(
            r#"import {{ definePlugin }} from {sdk:?}
const part = definePlugin({{
  name: 'LoopProviderProbe',
  provides: {{}},
  inject: ['agentLoop', 'modelProvider', 'sessionScope', 'branchLifecycle', 'timeline'],
  async apply(ctx: any) {{
    const agentLoop = ctx.use('agentLoop')
    const modelProvider = ctx.use('modelProvider')
    const scope = ctx.use('sessionScope')
    const lifecycle = ctx.use('branchLifecycle')
    const timeline = ctx.use('timeline')
    void (async () => {{
      const active = await lifecycle.activated()
      if (!active) return
      const state = await agentLoop.state()
      const idleStop = await agentLoop.stopTurn('turn-none', 'idle')
      const compactSeq = await agentLoop.compact()
      const progress = await modelProvider.progress()

      let releaseLoop!: () => void
      const loopCancel = new Promise<void>((r) => {{ releaseLoop = r }})
      const loopSeen: any[] = []
      await agentLoop.observe(async (snap: any) => {{
        loopSeen.push(snap)
        releaseLoop()
      }}, () => loopCancel)

      let releaseProv!: () => void
      const provCancel = new Promise<void>((r) => {{ releaseProv = r }})
      const provSeen: any[] = []
      await modelProvider.observe(async (prog: any) => {{
        provSeen.push(prog)
        releaseProv()
      }}, () => provCancel)

      const routedState = await scope.lineCall({{
        lineId: 'main', service: 'agentLoop', method: 'state', args: [],
      }})
      const routedProgress = await scope.lineCall({{
        lineId: 'main', service: 'modelProvider', method: 'progress', args: [],
      }})
      let loopObserveCode = 'unexpected-ok'
      try {{
        await scope.lineCall({{
          lineId: 'main', service: 'agentLoop', method: 'observe', args: [],
        }})
      }} catch (error: any) {{
        loopObserveCode = error?.code ?? String(error)
      }}
      let provObserveCode = 'unexpected-ok'
      try {{
        await scope.lineCall({{
          lineId: 'main', service: 'modelProvider', method: 'observe', args: [],
        }})
      }} catch (error: any) {{
        provObserveCode = error?.code ?? String(error)
      }}

      await timeline.append({{
        type: 'loop-provider-probe',
        name: 'report',
        data: {{
          phase: state.phase,
          idleStop,
          compactPositive: Number(compactSeq) > 0,
          progressText: progress.text,
          loopObserved: loopSeen.map((s) => s.phase),
          provObserved: provSeen.map((p) => p.text),
          routedPhase: routedState.phase,
          routedText: routedProgress.text,
          loopObserveCode,
          provObserveCode,
        }},
      }})
    }})()
  }},
}})
export default definePlugin({{
  name: 'LoopProviderProbe',
  inject: ['partRegistry'],
  async apply(ctx: any) {{
    await ctx.use('partRegistry').registerDefinition('branch', 'LoopProviderProbe', part)
  }},
}})
"#
        ),
    )
    .unwrap();
    let mut part = branch_part();
    part.rows = vec![json!({
        "id": "loop-provider-probe",
        "name": plugin_path,
        "provides": {},
        "config": {},
    })];
    let config = ServerConfig {
        unix_path: Some(home.join("server.sock")),
        database_path: Some(home.join("sessions.sqlite")),
        session_typescript: Some(part),
        ..Default::default()
    };
    let (server, agent) = launch_stored(config).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    loaded(&server, "LoopProviderProbe", 1).await;

    let session = agent.get_session(&id).unwrap();
    let report = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for event in branch_events(&session, "main", ..).await.unwrap() {
                if let EventKind::Extension(ext) = &event.kind
                    && ext.key() == "loop-provider-probe/report"
                {
                    return ext.data().clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("LoopProviderProbe wrote its report");

    assert_eq!(
        report,
        json!({
            "phase": "idle",
            "idleStop": null,
            "compactPositive": true,
            "progressText": "",
            "loopObserved": ["idle"],
            "provObserved": [""],
            "routedPhase": "idle",
            "routedText": "",
            "loopObserveCode": "methodNotRoutable",
            "provObserveCode": "methodNotRoutable",
        })
    );

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_branch_typescript_prompt_and_context_preparation_faces_cross_the_bridge() {
    let home = std::env::temp_dir().join(format!(
        "dm-prompt-ctx-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let plugin_dir = std::env::temp_dir().join(format!(
        "dm-prompt-ctx-plugin-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let sdk = std::env::var("DIM_TEST_RUTIS_SDK").expect("DIM_TEST_RUTIS_SDK");
    let plugin_path = plugin_dir.join("prompt-context-probe.ts");
    std::fs::write(
        &plugin_path,
        format!(
            r#"import {{ definePlugin }} from {sdk:?}
let sourceRevision = 1
const sessionPart = definePlugin({{
  name: 'PromptContextSessionSource',
  provides: {{}},
  inject: ['promptSources'],
  async apply(ctx: any) {{
    await ctx.use('promptSources').register('ts/reloadable', async (target: any) => ({{
      source: target.source,
      version: String(sourceRevision),
      body: `reloaded v${{sourceRevision}}`,
      scope: target.scope,
      delivery: 'context',
      order: 51,
    }}))
  }},
}})
const part = definePlugin({{
  name: 'PromptContextBranchProbe',
  provides: {{}},
  inject: ['prompt', 'contextPreparation', 'sessionScope', 'branchLifecycle', 'timeline'],
  async apply(ctx: any) {{
    const prompt = ctx.use('prompt')
    const contextPreparation = ctx.use('contextPreparation')
    const scope = ctx.use('sessionScope')
    const lifecycle = ctx.use('branchLifecycle')
    const timeline = ctx.use('timeline')
    void (async () => {{
      const active = await lifecycle.activated()
      if (!active) return
      const target = {{ source: 'ts/probe', scope: {{ kind: 'branch', timeline: 'main' }} }}
      const reloadTarget = {{ source: 'ts/reloadable', scope: target.scope }}
      const adopt = await prompt.configure({{
        sources: [{{
          target,
          entry: {{
            source: 'ts/probe',
            version: '1',
            body: 'adopted from ts',
            scope: target.scope,
            delivery: 'context',
            order: 50,
          }},
          version: 2,
        }}],
        reload: [reloadTarget],
      }})
      const versionAfterAdopt = Number(await prompt.adoptedVersion(target))
      sourceRevision = 2
      const reloadAgain = await prompt.configure({{
        reload: [reloadTarget],
      }})
      const stale = await prompt.configure({{
        sources: [{{
          target,
          entry: {{
            source: 'ts/probe',
            version: '0',
            body: 'stale',
            scope: target.scope,
            delivery: 'context',
            order: 50,
          }},
          version: 1,
        }}],
      }})
      const routedWithdraw = await scope.lineCall({{
        lineId: 'main',
        service: 'prompt',
        method: 'configure',
        args: [{{ sources: [{{ target, entry: null, version: 3 }}] }}],
      }})
      const versionAfterWithdraw = Number(await prompt.adoptedVersion(target))
      let duplicateCode = 'unexpected-ok'
      try {{
        await prompt.configure({{
          sources: [{{ target, entry: null }}],
          reload: [target],
        }})
      }} catch (error: any) {{
        duplicateCode = error?.code ?? String(error)
      }}
      let unknownReloadCode = 'unexpected-ok'
      try {{
        await prompt.configure({{
          reload: [{{ source: 'ts/missing', scope: target.scope }}],
        }})
      }} catch (error: any) {{
        unknownReloadCode = error?.code ?? String(error)
      }}
      let usageCode = 'unexpected-ok'
      try {{
        await contextPreparation.usage()
      }} catch (error: any) {{
        usageCode = error?.code ?? String(error)
      }}
      let routedUsageCode = 'unexpected-ok'
      let routedUsageOwnerCode = 'missing'
      try {{
        await scope.lineCall({{
          lineId: 'main',
          service: 'contextPreparation',
          method: 'usage',
          args: [],
        }})
      }} catch (error: any) {{
        routedUsageCode = error?.code ?? String(error)
        routedUsageOwnerCode = error?.data?.owner?.code ?? error?.data?.code ?? 'missing'
      }}
      await timeline.append({{
        type: 'prompt-context-probe',
        name: 'report',
        data: {{
          adopt,
          versionAfterAdopt,
          reloadAgain,
          stale,
          routedWithdraw,
          versionAfterWithdraw,
          duplicateCode,
          unknownReloadCode,
          usageCode,
          routedUsageCode,
          routedUsageOwnerCode,
        }},
      }})
    }})()
  }},
}})
export default definePlugin({{
  name: 'PromptContextProbe',
  inject: ['partRegistry'],
  async apply(ctx: any) {{
    const registry = ctx.use('partRegistry')
    await registry.registerDefinition('session', 'PromptContextSessionSource', sessionPart)
    await registry.registerDefinition('branch', 'PromptContextBranchProbe', part)
  }},
}})
"#
        ),
    )
    .unwrap();
    let mut part = branch_part();
    part.rows = vec![json!({
        "id": "prompt-context-probe",
        "name": plugin_path,
        "provides": {},
        "config": {},
    })];
    let config = ServerConfig {
        unix_path: Some(home.join("server.sock")),
        database_path: Some(home.join("sessions.sqlite")),
        session_typescript: Some(part),
        ..Default::default()
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::mock_hosts(&mut builder);
    defaults::install_with_prompt_capability(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
    );
    builder.session_value(Arc::new(
        dim_agent_capabilities::permission::PermissionRules::empty(),
    ));
    dim_agent_capabilities::prompt::sources::install_empty(&mut builder);
    let server = serve(builder, config).await.unwrap();
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    loaded(&server, "PromptContextBranchProbe", 1).await;

    let session = agent.get_session(&id).unwrap();
    let report = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for event in branch_events(&session, "main", ..).await.unwrap() {
                if let EventKind::Extension(ext) = &event.kind
                    && ext.key() == "prompt-context-probe/report"
                {
                    return ext.data().clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("PromptContextProbe wrote its report");

    assert_eq!(
        report,
        json!({
            "adopt": "adopted",
            "versionAfterAdopt": 2,
            "reloadAgain": "adopted",
            "stale": "superseded",
            "routedWithdraw": "adopted",
            "versionAfterWithdraw": 3,
            "duplicateCode": "invalid_input",
            "unknownReloadCode": "source_failed",
            "usageCode": "model",
            "routedUsageCode": "owner",
            "routedUsageOwnerCode": "model",
        })
    );
    let snap = session
        .line("main")
        .unwrap()
        .get::<dim_agent_capabilities::prompt::state::PromptSnapshot>()
        .unwrap();
    let main_scope = dim_agent_types::PromptScope::Branch {
        timeline: "main".into(),
    };
    assert_eq!(
        snap.entries
            .get(&("ts/reloadable".into(), main_scope.clone()))
            .map(|entry| entry.body.as_str()),
        Some("reloaded v2")
    );
    assert!(!snap.entries.contains_key(&("ts/probe".into(), main_scope)));

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn code_mode_line_data_face_crosses_the_node_bridge() {
    let home = std::env::temp_dir().join(format!(
        "dm-codemode-ts-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let plugin_dir = std::env::temp_dir().join(format!(
        "dm-codemode-ts-plugin-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let sdk = std::env::var("DIM_TEST_RUTIS_SDK").expect("DIM_TEST_RUTIS_SDK");
    let plugin_path = plugin_dir.join("codemode-line-probe.ts");
    std::fs::write(
        &plugin_path,
        format!(
            r#"import {{ definePlugin }} from {sdk:?}
const part = definePlugin({{
  name: 'CodeModeLineBranchProbe',
  provides: {{}},
  inject: ['codeModeLine', 'sessionScope', 'branchLifecycle', 'timeline'],
  async apply(ctx: any) {{
    const codeModeLine = ctx.use('codeModeLine')
    const scope = ctx.use('sessionScope')
    const lifecycle = ctx.use('branchLifecycle')
    const timeline = ctx.use('timeline')
    void (async () => {{
      const active = await lifecycle.activated()
      if (!active) return
      const validReq = {{
        outerCallId: 'c1',
        code: 'return 1;',
        context: {{ turnId: 't1', requestId: 'r1', branchId: 'main' }},
      }}
      const emptyCodeReq = {{
        outerCallId: 'c1',
        code: '',
        context: {{ turnId: 't1', requestId: 'r1', branchId: 'main' }},
      }}
      const emptyCallReq = {{
        outerCallId: '   ',
        code: 'return 1;',
        context: {{ turnId: 't1', requestId: 'r1', branchId: 'main' }},
      }}
      let directEmptyCode = 'unexpected-ok'
      try {{
        await codeModeLine.run(emptyCodeReq)
      }} catch (error: any) {{
        directEmptyCode = error?.code ?? String(error)
      }}
      let directEmptyCall = 'unexpected-ok'
      try {{
        await codeModeLine.run(emptyCallReq)
      }} catch (error: any) {{
        directEmptyCall = error?.code ?? String(error)
      }}
      let routedCode = 'unexpected-ok'
      let routedOwnerCode = 'missing'
      try {{
        await scope.lineCall({{
          lineId: 'main',
          service: 'codeModeLine',
          method: 'run',
          args: [emptyCodeReq],
        }})
      }} catch (error: any) {{
        routedCode = error?.code ?? String(error)
        routedOwnerCode = error?.data?.owner?.code ?? error?.data?.code ?? 'missing'
      }}
      const directNoBatch = await codeModeLine.run(validReq)
      const routedNoBatch = await scope.lineCall({{
        lineId: 'main',
        service: 'codeModeLine',
        method: 'run',
        args: [validReq],
      }})
      await timeline.append({{
        type: 'codemode-line-probe',
        name: 'report',
        data: {{
          directEmptyCode,
          directEmptyCall,
          routedCode,
          routedOwnerCode,
          directIsError: Boolean(directNoBatch?.isError),
          routedIsError: Boolean(routedNoBatch?.isError),
          sameContent: directNoBatch?.content === routedNoBatch?.content,
          mentionsBatch: typeof directNoBatch?.content === 'string'
            && directNoBatch.content.includes('no active tool binding'),
        }},
      }})
    }})()
  }},
}})
export default definePlugin({{
  name: 'CodeModeLineProbe',
  inject: ['partRegistry'],
  async apply(ctx: any) {{
    const registry = ctx.use('partRegistry')
    await registry.registerDefinition('branch', 'CodeModeLineBranchProbe', part)
  }},
}})
"#
        ),
    )
    .unwrap();
    let mut part = branch_part();
    part.rows = vec![json!({
        "id": "codemode-line-probe",
        "name": plugin_path,
        "provides": {},
        "config": {},
    })];
    let config = ServerConfig {
        unix_path: Some(home.join("server.sock")),
        database_path: Some(home.join("sessions.sqlite")),
        session_typescript: Some(part),
        ..Default::default()
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::mock_hosts(&mut builder);
    defaults::install_with_prompt_capability(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
    );
    builder.session_value(Arc::new(
        dim_agent_capabilities::permission::PermissionRules::empty(),
    ));
    dim_agent_capabilities::prompt::sources::install_empty(&mut builder);
    dim_codemode::install(&mut builder);
    let server = serve(builder, config).await.unwrap();
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    loaded(&server, "CodeModeLineBranchProbe", 1).await;

    let session = agent.get_session(&id).unwrap();
    let report = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for event in branch_events(&session, "main", ..).await.unwrap() {
                if let EventKind::Extension(ext) = &event.kind
                    && ext.key() == "codemode-line-probe/report"
                {
                    return ext.data().clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("CodeModeLineProbe wrote its report");

    assert_eq!(
        report,
        json!({
            "directEmptyCode": "invalid_input",
            "directEmptyCall": "invalid_input",
            "routedCode": "owner",
            "routedOwnerCode": "invalid_input",
            "directIsError": true,
            "routedIsError": true,
            "sameContent": true,
            "mentionsBatch": true,
        })
    );

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn code_mode_slots_data_face_crosses_the_node_bridge() {
    let home = std::env::temp_dir().join(format!(
        "dm-codemode-slots-ts-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let plugin_dir = std::env::temp_dir().join(format!(
        "dm-codemode-slots-ts-plugin-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let sdk = std::env::var("DIM_TEST_RUTIS_SDK").expect("DIM_TEST_RUTIS_SDK");
    let plugin_path = plugin_dir.join("codemode-slots-probe.ts");
    std::fs::write(
        &plugin_path,
        format!(
            r#"import {{ definePlugin }} from {sdk:?}
const neverCancel = () => new Promise<void>(() => {{}})
const branchPart = definePlugin({{
  name: 'CodeModeSlotsBranchProbe',
  provides: {{}},
  inject: ['codeModeSlots', 'branchLifecycle', 'timeline'],
  async apply(ctx: any) {{
    const slots = ctx.use('codeModeSlots')
    const lifecycle = ctx.use('branchLifecycle')
    const timeline = ctx.use('timeline')
    void (async () => {{
      const active = await lifecycle.activated()
      if (!active) return
      const value = await slots.run(async () => ({{ ok: 7 }}), neverCancel)
      const voidValue = await slots.run(async () => {{}}, neverCancel)
      let workErrCode = 'none'
      let workCauseCode = 'none'
      try {{
        await slots.run(async () => {{
          throw Object.assign(new Error('boom'), {{ code: 'bad_step' }})
        }}, neverCancel)
      }} catch (error: any) {{
        workErrCode = error?.code ?? String(error)
        workCauseCode = error?.data?.causeCode ?? 'missing'
      }}
      let firstEntered!: () => void
      const firstReady = new Promise<void>(resolve => {{ firstEntered = resolve }})
      let releaseFirst!: () => void
      const firstGate = new Promise<void>(resolve => {{ releaseFirst = resolve }})
      const first = slots.run(async () => {{
        firstEntered()
        await firstGate
        return 'first-done'
      }}, neverCancel)
      await firstReady
      let secondEntered = false
      let cancelSecond!: () => void
      const secondCancelPromise = new Promise<void>(resolve => {{ cancelSecond = resolve }})
      const second = slots.run(async () => {{
        secondEntered = true
        return 'second-unexpected'
      }}, () => secondCancelPromise)
      let thirdEntered = false
      const third = slots.run(async () => {{
        thirdEntered = true
        return 'third-done'
      }}, neverCancel)
      await new Promise(resolve => setTimeout(resolve, 30))
      const blockedWhileHeld = !secondEntered && !thirdEntered
      cancelSecond()
      let waitingCancelCode = 'none'
      try {{
        await second
      }} catch (error: any) {{
        waitingCancelCode = error?.code ?? String(error)
      }}
      releaseFirst()
      const firstResult = await first
      const thirdResult = await third
      let inflightEntered!: () => void
      const inflightReady = new Promise<void>(resolve => {{ inflightEntered = resolve }})
      let cancelInflight!: () => void
      const inflightCancelPromise = new Promise<void>(resolve => {{ cancelInflight = resolve }})
      const inflight = slots.run(async () => {{
        inflightEntered()
        await new Promise<void>(() => {{}})
      }}, () => inflightCancelPromise)
      await inflightReady
      cancelInflight()
      let inflightCancelCode = 'none'
      try {{
        await inflight
      }} catch (error: any) {{
        inflightCancelCode = error?.code ?? String(error)
      }}
      const afterCancel = await slots.run(async () => 'after-cancel', neverCancel)
      await timeline.append({{
        type: 'codemode-slots-probe',
        name: 'report',
        data: {{
          value,
          voidValue,
          workErrCode,
          workCauseCode,
          blockedWhileHeld,
          waitingCancelCode,
          secondEntered,
          firstResult,
          thirdResult,
          thirdEntered,
          inflightCancelCode,
          afterCancel,
        }},
      }})
    }})()
  }},
}})
export default definePlugin({{
  name: 'CodeModeSlotsProbe',
  inject: ['partRegistry', 'codeModeSlots', 'managementMethods'],
  async apply(ctx: any) {{
    const registry = ctx.use('partRegistry')
    const slots = ctx.use('codeModeSlots')
    const methods = ctx.use('managementMethods')
    await registry.registerDefinition('branch', 'CodeModeSlotsBranchProbe', branchPart)
    await methods.register(
      'slotsprobe',
      ['hold', 'ping'].map(name => ({{
        name: `slotsprobe.${{name}}`,
        mutating: false,
        interruption: 'report',
        progress: false,
      }})),
      async (call: any) => {{
        if (call.method === 'slotsprobe.hold') {{
          let entered!: () => void
          const ready = new Promise<void>(resolve => {{ entered = resolve }})
          void slots.run(async () => {{
            entered()
            await new Promise<void>(() => {{}})
          }}, neverCancel).catch(() => {{}})
          await ready
          return {{ kind: 'value', value: {{ entered: true }} }}
        }}
        const ping = await slots.run(async () => 'pong', neverCancel)
        return {{ kind: 'value', value: {{ ping }} }}
      }},
    )
  }},
}})
"#
        ),
    )
    .unwrap();
    let mut part = branch_part();
    part.rows = vec![json!({
        "id": "codemode-slots-probe",
        "name": plugin_path,
        "provides": {},
        "config": {},
    })];
    let config = ServerConfig {
        unix_path: Some(home.join("server.sock")),
        database_path: Some(home.join("sessions.sqlite")),
        session_typescript: Some(part),
        ..Default::default()
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::mock_hosts(&mut builder);
    defaults::install_with_prompt_capability(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
    );
    builder.session_value(Arc::new(
        dim_agent_capabilities::permission::PermissionRules::empty(),
    ));
    dim_agent_capabilities::prompt::sources::install_empty(&mut builder);
    dim_codemode::install_with_config(
        &mut builder,
        dim_codemode::CodeModeConfig {
            max_programs: 1,
            max_programs_per_session: 1,
            ..Default::default()
        },
    );
    let server = serve(builder, config).await.unwrap();
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    loaded(&server, "CodeModeSlotsBranchProbe", 1).await;

    let session = agent.get_session(&id).unwrap();
    let report = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for event in branch_events(&session, "main", ..).await.unwrap() {
                if let EventKind::Extension(ext) = &event.kind
                    && ext.key() == "codemode-slots-probe/report"
                {
                    return ext.data().clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("CodeModeSlotsProbe wrote its report");

    assert_eq!(
        report,
        json!({
            "value": { "ok": 7 },
            "voidValue": null,
            "workErrCode": "work_failed",
            "workCauseCode": "bad_step",
            "blockedWhileHeld": true,
            "waitingCancelCode": "cancelled",
            "secondEntered": false,
            "firstResult": "first-done",
            "thirdResult": "third-done",
            "thirdEntered": true,
            "inflightCancelCode": "cancelled",
            "afterCancel": "after-cancel",
        })
    );

    let held = client.rpc("slotsprobe.hold", json!({})).await;
    assert_eq!(held["result"]["entered"], true, "{held}");
    let loader = server.service::<rutis_loader::Loader>().unwrap();
    tokio::time::timeout(Duration::from_secs(10), loader.restart("CodeMode"))
        .await
        .expect("restarting CodeMode drains the hanging JS slot holder")
        .unwrap();
    let ping = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let reply = client.rpc("slotsprobe.ping", json!({})).await;
            if reply.get("result").is_some() {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("slotsprobe re-binds to the restarted codeModeSlots");
    assert_eq!(ping["result"]["ping"], "pong", "{ping}");

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}
