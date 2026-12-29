use crate::compaction_support;
use crate::process_support;
use crate::task_store;
use dim_agent_capabilities::host_platform::toolchain::Toolchains;
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_capabilities::{
    agent_loop::wait,
    defaults::adapters::DefaultPrepareModelPlugin,
    file_storage::FileStoragePlugin,
    history::HistoryRenderer,
    host::*,
    host_platform::execution_settings::{ExecutionSettings, Switches},
    host_platform::{
        Decoder, EXEC_SHELL_CONFIG_INVALID, EXEC_SHELL_UNAVAILABLE, ExecShellRuntime, HostFacts,
        HostPlatform, HostPlatformConfig, HostPlatformPlugin, OutputEncoding, OutputPageError,
        ShellEdition, ShellSource, ShellStatus, resolve_shell, testing as platform_testing,
        truncate_preview,
    },
    timeline_tree::TimelineTree,
    workspace_tools::{
        self, WorkspaceToolsConfig,
        background::{BackgroundExec, WAKE_RESULT_TAG, WAKE_TASK_TAG, testing},
    },
};
use dim_agent_runtime::testing::MinimalHost;
use dim_agent_runtime::testing::{branch_events, timeline_events};
use dim_agent_runtime::*;
use dim_agent_types::*;
use process_support::{alive, pid_in};
use rutis::host::diagnostics::RuntimeDiagnostics;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, InstanceId, Key, TypeKey};
use rutis::{Ctx, Plugin};
use rutis_bridge::session::{HostDispatch, Value as BridgeValue, decode_value, host_key, settle};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const FLOW_GUARD: Duration = Duration::from_secs(60);
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Vec<(String, Value)>>>,
    count: AtomicUsize,
}
impl Script {
    fn push(&self, calls: &[(&str, Value)]) {
        self.replies.lock().unwrap().push_back(
            calls
                .iter()
                .map(|(name, input)| (name.to_string(), input.clone()))
                .collect(),
        );
    }
}
fn last_task(text: &str) -> Option<String> {
    let start = text.rfind("Task ID: ")? + "Task ID: ".len();
    Some(
        text[start..]
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
            .collect(),
    )
}
fn substitute(value: &Value, task: &Option<String>) -> Value {
    match value {
        Value::String(text) if text == "$TASK" => json!(task.clone().unwrap_or_default()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), substitute(value, task)))
                .collect(),
        ),
        other => other.clone(),
    }
}
impl ModelDriver for Script {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let seen = serde_json::to_string(&request.messages).unwrap();
            let task = last_task(&seen);
            let id = format!("m{}", self.count.fetch_add(1, Ordering::Relaxed));
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: id.clone(),
            })];
            let reason = match self.replies.lock().unwrap().pop_front() {
                Some(calls) => {
                    for (index, (name, input)) in calls.into_iter().enumerate() {
                        let Value::Object(input) = substitute(&input, &task) else {
                            unreachable!()
                        };
                        chunks.push(Ok(ModelChunk::ToolStart {
                            id: format!("{id}-{index}"),
                            name: name.clone(),
                        }));
                        chunks.push(Ok(ModelChunk::ToolUse(ToolCall {
                            id: format!("{id}-{index}"),
                            name,
                            input,
                        })));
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

struct PlatformPlugin(Arc<HostPlatform>);
impl Plugin for PlatformPlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "TestHostPlatform"
    }
    async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
        ctx.provide_as::<HostPlatform>(self.0.clone())?;
        Ok(())
    }
}
fn test_platform(platform: HostPlatform) -> impl FnOnce(&mut AgentBuilder) {
    let platform = Arc::new(platform);
    move |builder| {
        builder.plugin(move |_| Ok(Box::new(PlatformPlugin(platform.clone()))));
    }
}
fn configured_platform(home: PathBuf) -> impl FnOnce(&mut AgentBuilder) {
    move |builder| {
        let files = FileStoragePlugin::new(vec![home]);
        builder.plugin(move |_| Ok(Box::new(files.clone())));
        builder.plugin(|names| {
            Ok(Box::new(HostPlatformPlugin::new(
                names,
                HostPlatformConfig {
                    execution: names.key()?,
                    toolchain: names.key()?,
                    exec_shell_file: Some((0, "exec-shell.json".into())),
                    home: None,
                },
            )?))
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hook {
    None,
    RewriteTask,
}

type Probed = Vec<(String, Arc<Timeline>, Ctx)>;
#[derive(Clone, Default)]
struct Seen {
    timelines: Arc<Mutex<Probed>>,
    tree: Arc<Mutex<Option<Arc<TimelineTree>>>>,
}
impl Seen {
    fn timeline(&self, branch: &str) -> Arc<Timeline> {
        self.timelines
            .lock()
            .unwrap()
            .iter()
            .rfind(|(id, ..)| id == branch)
            .map(|(_, timeline, _)| timeline.clone())
            .expect("probed branch")
    }
    fn restart_background(
        &self,
        branch: &str,
        diagnostics: rutis::host::diagnostics::RuntimeDiagnostics,
    ) -> BoxFuture<'static, std::result::Result<(), Arc<ErrorKind>>> {
        let id = diagnostics
            .plugins
            .into_iter()
            .find(|plugin| plugin.name == "BackgroundExec")
            .unwrap()
            .id;
        let timelines = self.timelines.lock().unwrap();
        let (.., ctx) = timelines.iter().rfind(|(id, ..)| id == branch).unwrap();
        ctx.view(id).unwrap().restart()
    }
    #[allow(
        dead_code,
        reason = "the probe keeps its tree for the flows that read it"
    )]
    fn tree(&self) -> Arc<TimelineTree> {
        self.tree.lock().unwrap().clone().expect("probed tree")
    }
    fn ctx(&self, branch: &str) -> Ctx {
        self.timelines
            .lock()
            .unwrap()
            .iter()
            .rfind(|(id, ..)| id == branch)
            .map(|(.., ctx)| ctx.clone())
            .expect("probed branch")
    }
}
struct Probe {
    hook: Hook,
    seen: Seen,
    timeline: Key<Timeline>,
    identity: Key<BranchLifecycle>,
    tree: Key<TimelineTree>,
}
impl Probe {
    fn new(names: &Names<'_>, hook: Hook, seen: Seen) -> rutis::Result<Self> {
        Ok(Self {
            hook,
            seen,
            timeline: names.key()?,
            identity: names.key()?,
            tree: names.key()?,
        })
    }
}
impl DynPlugin for Probe {
    fn name(&self) -> &str {
        "Probe"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.timeline.erase(),
            self.identity.erase(),
            self.tree.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let identity = ctx.require_at(&self.identity)?;
            let tree = ctx.require_at(&self.tree)?;
            self.seen.timelines.lock().unwrap().push((
                identity.identity().branch_id.clone(),
                timeline.clone(),
                ctx.clone(),
            ));
            *self.seen.tree.lock().unwrap() = Some(tree);
            let hook = self.hook;
            if hook == Hook::RewriteTask {
                dim_agent_runtime::testing::timeline_before(
                    &timeline,
                    ctx,
                    "probe",
                    &["exec/started"],
                    move |mut draft| {
                        if let EventKind::ExecStarted(data) = &mut draft.kind {
                            data.task_id = format!("{}-hooked", data.task_id);
                        }
                        Ok(draft)
                    },
                )?;
            }
            Ok(Effect::Done)
        })
    }
}

struct Harness {
    root: Ctx,
    store: Arc<task_store::TaskStore>,
    agent: MinimalHost,
    model: Arc<Script>,
    cwd: PathBuf,
    output_root: PathBuf,
    seen: Seen,
}

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("dim-local-exec-{}-{name}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    std::fs::canonicalize(path).unwrap()
}

async fn platform(extra: &[(&str, &str)]) -> HostFacts {
    let mut env: Vec<_> = std::env::vars_os().collect();
    env.retain(|(key, _)| key != "SHELL");
    env.push(("SHELL".into(), "/bin/bash".into()));
    let mut facts = HostFacts::from_process(resolve_shell(Ok(None), &env).await).unwrap();
    facts.execution = Some(Arc::new(ExecutionSettings::fixed(Switches::default())));
    facts.env.extend(
        extra
            .iter()
            .map(|(key, value)| (OsString::from(key), OsString::from(value))),
    );
    facts
}

impl Harness {
    async fn new(facts: HostFacts, hook: Hook) -> Self {
        Self::with_context(facts, hook, false).await
    }
    async fn new_compacting(facts: HostFacts, hook: Hook) -> Self {
        Self::with_context(facts, hook, true).await
    }
    async fn with_context(mut facts: HostFacts, hook: Hook, compacting: bool) -> Self {
        let cwd = scratch("cwd");
        facts.home = cwd.clone();
        facts.env.retain(|(name, _)| name != "HOME");
        facts.env.push(("HOME".into(), cwd.as_os_str().into()));
        Self::with_platform_context(
            test_platform(platform_testing::platform_with(facts)),
            hook,
            cwd,
            compacting,
        )
        .await
    }
    async fn with_platform(
        platform: impl FnOnce(&mut AgentBuilder),
        hook: Hook,
        cwd: PathBuf,
    ) -> Self {
        Self::with_platform_context(platform, hook, cwd, false).await
    }
    async fn with_platform_context(
        platform: impl FnOnce(&mut AgentBuilder),
        hook: Hook,
        cwd: PathBuf,
        compacting: bool,
    ) -> Self {
        let store = Arc::new(task_store::TaskStore::default());
        let output_root = scratch("output");
        let model = Arc::new(Script::default());
        let seen = Seen::default();
        let mut builder = AgentBuilder::new(AgentConfig::default());
        platform(&mut builder);
        builder
            .timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store.clone()))
            .session_value(Arc::new(HistoryRenderer::default()))
            .process_value(Arc::new(ModelHost(model.clone())))
            .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
            .session_value(Arc::new(ContextModelHost(compacting.then(|| {
                Arc::new(compaction_support::Window::default()) as Arc<dyn ResolveContextModel>
            }))))
            .session_value(Arc::new(CompactionStrategyHost(compacting.then(|| {
                Arc::new(compaction_support::Window::default()) as Arc<dyn CompactionStrategy>
            }))))
            .require_feature(
                Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                    Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
                }),
            );
        if compacting {
            dim_agent_capabilities::defaults::install_with_prompt(
                &mut builder,
                Arc::new(EmptyPrompt),
                Some(ConfigureUpdate {
                    sources: Vec::new(),
                    model: Some(ModelSelection {
                        provider_id: "mock".into(),
                        model_id: "window".into(),
                        capability_snapshot: None,
                        config: None,
                        metadata: None,
                    }),
                }),
            );
        } else {
            dim_agent_capabilities::defaults::install(&mut builder);
        }
        workspace_tools::install(
            &mut builder,
            WorkspaceToolsConfig {
                boundary: None,
                output_root: output_root.clone(),
            },
        );
        wait::install(&mut builder);
        let probes = seen.clone();
        builder.require_feature(Feature::new("Probe").branch("Probe", move |names| {
            Ok(Box::new(Probe::new(names, hook, probes.clone())?))
        }));
        let agent = MinimalHost::start_with(&builder, |root, _| {
            root.provide_as::<ExecutionSettings>(Arc::new(ExecutionSettings::fixed(
                Switches::default(),
            )))?;
            root.provide_as::<Toolchains>(Arc::new(Toolchains::fixed(vec![])))?;
            Ok(())
        })
        .await
        .unwrap();
        let process: Vec<_> = agent
            .loader()
            .entries()
            .into_iter()
            .filter(|row| row.instance.is_none())
            .filter_map(|row| row.view)
            .collect();
        wait_active(
            agent.root(),
            &process,
            FLOW_GUARD,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        Self {
            root: agent.root().clone(),
            store,
            agent,
            model,
            cwd,
            output_root,
            seen,
        }
    }
    fn config(&self) -> SessionConfig {
        SessionConfig {
            cwd: self.cwd.to_string_lossy().into_owned(),
            tools: Some(vec!["exec".into(), "exec_stop".into(), "wait".into()]),
            permission_policy: dim_agent_runtime::PermissionPolicy {
                preset: dim_agent_runtime::PermissionPreset::FullAccess,
                ..Default::default()
            },
            ..SessionConfig::default()
        }
    }
    async fn session(&self) -> Session {
        self.agent
            .create_session(self.config(), Default::default())
            .await
            .unwrap()
    }
    async fn run(&self, session: &Session, calls: &[(&str, Value)]) {
        self.model.push(calls);
        session
            .submit("go".into(), InputMode::Queue, "main")
            .await
            .unwrap();
    }
    async fn shutdown(self) {
        self.agent.close().await.unwrap();
    }
}

async fn local_events(session: &Session) -> Vec<Arc<AgentEvent>> {
    branch_events(session, "main", ..).await.unwrap()
}

async fn until(
    session: &Session,
    what: &str,
    done: impl Fn(&[Arc<AgentEvent>]) -> bool,
) -> Vec<Arc<AgentEvent>> {
    let mut published = session
        .publication("main")
        .expect("main is a published line")
        .watch();
    tokio::time::timeout(FLOW_GUARD, async {
        loop {
            let events = local_events(session).await;
            if done(&events) {
                return events;
            }
            if published.changed().await.is_err() {
                panic!("the branch closed while waiting for {what}: {events:#?}");
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {what}: no publication at sequence {} for {FLOW_GUARD:?}",
            published.borrow().0
        )
    })
}

fn results(events: &[Arc<AgentEvent>]) -> Vec<ToolResult> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data.results.iter().map(|r| r.result.clone())),
            _ => None,
        })
        .flatten()
        .collect()
}

fn text(result: &ToolResult) -> &str {
    match &result.content {
        ToolContent::Text(text) => text,
        ToolContent::Blocks(_) => panic!("exec returns text"),
    }
}

fn code(result: &ToolResult) -> Option<&str> {
    result.structured_content.as_ref()?.get("code")?.as_str()
}

fn count(events: &[Arc<AgentEvent>], key: &str) -> usize {
    events
        .iter()
        .filter(|event| event.kind.key() == key)
        .count()
}

fn ended(events: &[Arc<AgentEvent>]) -> Vec<(Arc<AgentEvent>, ExecEndedData)> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ExecEnded(data) => Some((event.clone(), data.clone())),
            _ => None,
        })
        .collect()
}

fn notifications(events: &[Arc<AgentEvent>]) -> Vec<(String, String)> {
    let tag = |event: &AgentEvent, prefix: &str| {
        event
            .tags
            .iter()
            .flatten()
            .find_map(|tag| tag.strip_prefix(prefix).map(str::to_owned))
    };
    events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::InputMessage(_)))
        .filter_map(|event| Some((tag(event, WAKE_TASK_TAG)?, tag(event, WAKE_RESULT_TAG)?)))
        .collect()
}

fn task_of(result: &ToolResult) -> String {
    last_task(text(result)).expect("running content names the task")
}

fn tool_results(events: &[Arc<AgentEvent>]) -> usize {
    count(events, "step/tool-result")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_local_execution_assembly_passes_the_assembly_check() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    session
        .branch(
            "main".into(),
            session.sequence("main").unwrap(),
            BranchOptions {
                prompt: "check".into(),
                source: BranchSource::Host {
                    operation_id: "check".into(),
                },
                title: None,
            },
        )
        .await
        .unwrap();
    let findings = harness.agent.check_assembly().unwrap();
    assert!(findings.is_empty(), "{findings:?}");
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exec_and_external_shell_callers_use_live_shell_preferences() {
    use tokio::io::AsyncReadExt;

    let home = scratch("shell-config");
    let config = home.join("exec-shell.json");
    std::fs::write(&config, "invalid json").unwrap();
    let harness = Harness::with_platform(
        configured_platform(home.clone()),
        Hook::None,
        scratch("cwd"),
    )
    .await;
    let platform = harness.root.get::<HostPlatform>().unwrap();
    let session = harness.session().await;

    let refusal = platform_testing::build_process_spec(&platform, "true", &harness.cwd)
        .await
        .err()
        .unwrap();
    assert_eq!(refusal.code, EXEC_SHELL_CONFIG_INVALID);
    assert!(refusal.reason.contains("Invalid exec shell config"));

    for (index, executable) in ["/bin/sh", "/bin/bash"].into_iter().enumerate() {
        std::fs::write(
            &config,
            json!({"version": 1, "executablePath": executable}).to_string(),
        )
        .unwrap();
        let command = "printf '%s' \"$0\"";
        let (spec, shell) = platform_testing::build_process_spec(&platform, command, &harness.cwd)
            .await
            .unwrap();
        assert_eq!(spec.executable, PathBuf::from(executable));
        assert_eq!(shell.executable_path, spec.executable);
        let mut process = platform_testing::spawn_tree(&platform, spec).unwrap();
        let mut output = Vec::new();
        process.stdout().read_to_end(&mut output).await.unwrap();
        assert!(process.wait().await.unwrap().success());
        let mut decoder = Decoder::default();
        let decoded = format!("{}{}", decoder.write(&output), decoder.end());
        assert_eq!(truncate_preview(&decoded), executable);

        harness
            .run(&session, &[("exec", json!({"command": command}))])
            .await;
        session.idle("main").await.unwrap();
        let events = local_events(&session).await;
        assert_eq!(tool_results(&events), index + 1);
        assert!(text(results(&events).last().unwrap()).contains(executable));
        assert!(Arc::ptr_eq(
            &platform,
            &harness.root.get::<HostPlatform>().unwrap()
        ));
    }

    std::fs::write(&config, r#"{"version":1,"executablePath":"/missing/sh"}"#).unwrap();
    let marker = harness.cwd.join("must-not-run");
    let command = "touch must-not-run";
    let refusal = platform_testing::build_process_spec(&platform, command, &harness.cwd)
        .await
        .err()
        .unwrap();
    assert_eq!(refusal.code, EXEC_SHELL_UNAVAILABLE);
    assert!(refusal.reason.contains("/missing/sh"));
    harness
        .run(&session, &[("exec", json!({"command": command}))])
        .await;
    session.idle("main").await.unwrap();
    let events = local_events(&session).await;
    assert_eq!(
        code(results(&events).last().unwrap()),
        Some("exec_shell_unavailable")
    );
    assert!(!marker.exists());

    std::fs::remove_file(&config).unwrap();
    harness
        .run(
            &session,
            &[("exec", json!({"command": "printf recovered"}))],
        )
        .await;
    session.idle("main").await.unwrap();
    let events = local_events(&session).await;
    assert!(text(results(&events).last().unwrap()).contains("recovered"));
    harness.shutdown().await;
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn foreground_output_is_canonical_and_offloaded_like_ts() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command": "printf 'ok\\377\\n'; printf 'err\\n' >&2; exit 3"}),
            )],
        )
        .await;
    let events = until(&session, "result", |events| tool_results(events) == 1).await;
    let result = &results(&events)[0];
    assert_eq!(result.is_error, Some(true));
    assert!(text(result).contains("ok<0xFF>"), "{}", text(result));
    assert!(text(result).contains("err"));
    assert!(text(result).ends_with("\n\nCommand exited with code 3."));
    assert!(!text(result).contains('\u{FFFD}'));

    session.idle("main").await.unwrap();
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command": "awk 'BEGIN { for (i=0; i<40000; i++) printf \"x\" }'"}),
            )],
        )
        .await;
    let events = until(&session, "offload", |events| tool_results(events) == 2).await;
    let result = &results(&events)[1];
    let content = text(result);
    let path = content
        .strip_prefix("Output saved to: ")
        .and_then(|rest| rest.lines().next())
        .expect(content);
    assert!(path.starts_with(&*harness.output_root.join(session.id()).to_string_lossy()));
    assert!(content.contains("Output bytes: 40000\n"));
    assert_eq!(std::fs::read(path).unwrap().len(), 40_000);
    let mode =
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(path).unwrap().permissions());
    assert_eq!(mode & 0o777, 0o600);

    session.idle("main").await.unwrap();
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command": "awk 'BEGIN { for (i=0; i<672000; i++) printf \"%0100d\", 0 }' | tr 0 y; echo end"}),
            )],
        )
        .await;
    let events = until(&session, "truncation", |events| tool_results(events) == 3).await;
    let result = &results(&events)[2];
    assert!(text(result).contains("Output file truncated at 67108864 bytes."));
    assert_eq!(result.is_error, None);
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[test]
fn exit_drains_output_even_when_offload_is_slow() {
    use std::sync::Condvar;
    const HOLD: Duration = Duration::from_secs(30);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .unwrap();

    fn capture_names(root: &std::path::Path) -> std::collections::BTreeSet<std::ffi::OsString> {
        std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name())
            .collect()
    }

    fn capture_size(
        root: &std::path::Path,
        before: &std::collections::BTreeSet<std::ffi::OsString>,
    ) -> Option<u64> {
        for entry in std::fs::read_dir(root).ok()?.flatten() {
            if before.contains(&entry.file_name()) {
                continue;
            }
            return entry.metadata().ok().map(|meta| meta.len());
        }
        None
    }

    runtime.block_on(async {
        let harness = Harness::new(platform(&[]).await, Hook::None).await;
        let session = harness.session().await;
        let output = harness.output_root.join(session.id());
        let mut sizes = Vec::new();

        for attempt in 0..8 {
            harness.run(&session, &[("exec", json!({"command": format!(
                "printf start > started-{attempt}; while [ ! -f go-{attempt} ]; do sleep 0.01; done; awk 'BEGIN {{ for (i=0; i<40000; i++) printf \"x\" }}'; printf done > done-{attempt}"
            )}))]).await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while !harness.cwd.join(format!("started-{attempt}")).exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let released = Arc::new((Mutex::new(false), Condvar::new()));
            let (entered, mut ready) = tokio::sync::mpsc::channel(2);
            let mut occupied = Vec::new();
            for _ in 0..2 {
                let blocker = released.clone();
                let entered = entered.clone();
                occupied.push(tokio::task::spawn_blocking(move || {
                    entered.blocking_send(()).unwrap();
                    let (done, wait) = &*blocker;
                    wait.wait_timeout_while(done.lock().unwrap(), HOLD, |done| !*done)
                        .unwrap()
                        .1
                        .timed_out()
                }));
            }
            drop(entered);
            ready.recv().await.unwrap();
            ready.recv().await.unwrap();
            std::fs::write(harness.cwd.join(format!("go-{attempt}")), "go").unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                while !harness.cwd.join(format!("done-{attempt}")).exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the command finishes while the offload is blocked");
            *released.0.lock().unwrap() = true;
            released.1.notify_all();
            for task in occupied {
                assert!(
                    !task.await.unwrap(),
                    "the offload hold expired before the release"
                );
            }
            tokio::time::timeout(FLOW_GUARD, session.idle("main")).await.unwrap().unwrap();
            let results = results(&local_events(&session).await);
            let result = results.last().unwrap();
            assert_eq!(result.is_error, None);
            let path = result.structured_content.as_ref().unwrap()["outputPath"].as_str().unwrap();
            let bytes = std::fs::read(path).unwrap();
            assert!(bytes.iter().all(|byte| *byte == b'x'));
            assert_eq!(
                bytes.len(),
                DRAIN_BYTES,
                "the whole output survives the release"
            );
            sizes.push(bytes.len());
        }
        assert_eq!(sizes, vec![DRAIN_BYTES; 8]);

        for attempt in 8..10 {
            let before = capture_names(&output);
            harness.run(&session, &[("exec", json!({"command": format!(
                "printf start > started-{attempt}; while [ ! -f go-{attempt} ]; do sleep 0.01; done; awk 'BEGIN {{ for (i=0; i<40000; i++) printf \"x\" }}'; printf done > done-{attempt}"
            )}))]).await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while !harness.cwd.join(format!("started-{attempt}")).exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let released = Arc::new((Mutex::new(false), Condvar::new()));
            let blocker = released.clone();
            let (entered, ready) = tokio::sync::oneshot::channel();
            let occupied = tokio::task::spawn_blocking(move || {
                entered.send(()).unwrap();
                let (done, wait) = &*blocker;
                wait.wait_timeout_while(done.lock().unwrap(), HOLD, |done| !*done)
                    .unwrap()
                    .1
                    .timed_out()
            });
            ready.await.unwrap();
            std::fs::write(harness.cwd.join(format!("go-{attempt}")), "go").unwrap();
            let observed = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let Some(size) = capture_size(&output, &before)
                        && size == DRAIN_BYTES as u64
                    {
                        return size;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the capture file reaches the whole output while the pool is occupied");
            assert_eq!(
                observed,
                DRAIN_BYTES as u64,
                "the capture file grew before the release"
            );
            *released.0.lock().unwrap() = true;
            released.1.notify_one();
            assert!(
                !occupied.await.unwrap(),
                "the capture must reach its length while the worker is still held"
            );
            tokio::time::timeout(FLOW_GUARD, session.idle("main")).await.unwrap().unwrap();
            let results = results(&local_events(&session).await);
            let result = results.last().unwrap();
            assert_eq!(result.is_error, None);
            let path = result.structured_content.as_ref().unwrap()["outputPath"].as_str().unwrap();
            let bytes = std::fs::read(path).unwrap();
            assert!(bytes.iter().all(|byte| *byte == b'x'));
            assert_eq!(
                bytes.len(),
                DRAIN_BYTES,
                "the whole output survives the release"
            );
        }

        harness.run(&session, &[("exec", json!({"command": "/bin/sh -c 'sleep 30 & printf inherited'"}))]).await;
        let events = tokio::time::timeout(
            Duration::from_secs(5),
            until(&session, "inherited pipe", |events| tool_results(events) == 11),
        )
        .await
        .expect("the tool result must arrive while the descendant still holds the pipe");
        let results = results(&events);
        assert!(text(results.last().unwrap()).contains("inherited"), "{}", text(results.last().unwrap()));
        session.idle("main").await.unwrap();
        harness.run(&session, &[("exec", json!({"command": "/bin/sh -c 'yes x & printf inherited'"}))]).await;
        until(&session, "writing descendant", |events| tool_results(events) == 12).await;
        harness.shutdown().await;
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unavailable_shell_or_a_missing_execution_port_refuses_the_payload() {
    let unavailable = HostFacts::from_process(ShellStatus::Unavailable {
        code: EXEC_SHELL_UNAVAILABLE,
        reason: "Selected command shell is unavailable: /opt/zsh".into(),
    })
    .unwrap();
    let harness = Harness::new(unavailable, Hook::None).await;
    let session = harness.session().await;
    let marker = harness.cwd.join("a");
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command": format!("touch {}", marker.display())}),
            )],
        )
        .await;
    let events = until(&session, "result", |events| tool_results(events) == 1).await;
    let result = &results(&events)[0];
    assert_eq!(code(result), Some("exec_shell_unavailable"));
    assert!(text(result).contains(EXEC_SHELL_UNAVAILABLE));
    assert!(text(result).contains("/opt/zsh"));
    assert!(!marker.exists());
    session.close().await.unwrap();
    harness.shutdown().await;

    let without_port = HostFacts::from_process(ShellStatus::Available(ExecShellRuntime {
        executable_path: "/bin/sh".into(),
        edition: ShellEdition::Sh,
        source: ShellSource::Fallback,
        output_encoding: OutputEncoding::Utf8,
    }))
    .unwrap();
    let harness = Harness::new(without_port, Hook::None).await;
    let session = harness.session().await;
    let marker = harness.cwd.join("b");
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command": format!("touch {}", marker.display())}),
            )],
        )
        .await;
    let events = until(&session, "result", |events| tool_results(events) == 1).await;
    let result = &results(&events)[0];
    assert_eq!(code(result), Some("isolation_config_invalid"));
    assert!(
        text(result).contains("no execution settings port"),
        "{}",
        text(result)
    );
    assert!(!marker.exists());
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn find_scans_only_its_starting_points() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    std::fs::create_dir_all(harness.cwd.join("src/node_modules")).unwrap();
    harness
        .run(
            &session,
            &[
                (
                    "exec",
                    json!({"command": "find -L src -name node_modules -type d"}),
                ),
                (
                    "exec",
                    json!({"command": "find src -not -path '*/node_modules/*' ! -name build"}),
                ),
                ("exec", json!({"command": "find src/node_modules -name x"})),
            ],
        )
        .await;
    let events = until(&session, "results", |events| tool_results(events) == 1).await;
    let results = results(&events);
    assert_eq!(text(&results[0]), "src/node_modules\n");
    assert_eq!(results[1].is_error, None, "{}", text(&results[1]));
    assert_eq!(code(&results[2]), Some("exec_high_cost_target_refused"));
    session.close().await.unwrap();
    harness.shutdown().await;
}

async fn refusals(commands: &[&str]) -> Vec<bool> {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    for directory in ["src", "src/build", "src/node_modules", "build", "target"] {
        std::fs::create_dir_all(harness.cwd.join(directory)).unwrap();
    }
    std::fs::write(harness.cwd.join("src/a.rs"), "fn main() {}\n").unwrap();
    let calls: Vec<(&str, Value)> = commands
        .iter()
        .map(|command| ("exec", json!({ "command": command })))
        .collect();
    harness.run(&session, &calls).await;
    let events = until(&session, "scan verdicts", |events| {
        results(events).len() >= commands.len()
    })
    .await;
    let results = results(&events);
    assert_eq!(results.len(), commands.len(), "one result per command");
    session.close().await.unwrap();
    harness.shutdown().await;
    results
        .iter()
        .map(|result| code(result) == Some("exec_high_cost_target_refused"))
        .collect()
}

async fn assert_verdicts(rows: &[(&str, bool)]) {
    let commands: Vec<&str> = rows.iter().map(|(command, _)| *command).collect();
    let refused = refusals(&commands).await;
    for ((command, expected), refused) in rows.iter().zip(refused) {
        match (expected, refused) {
            (false, true) => panic!("refused a command that scans nothing high-cost: {command}"),
            (true, false) => panic!("accepted a command that scans a high-cost path: {command}"),
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grep_refuses_only_the_directories_its_words_scan() {
    assert_verdicts(&[
        ("grep -rn build src", false),
        ("grep -m 5 build src", false),
        ("grep -m5 build src", false),
        ("grep --max-count=5 build src", false),
        ("grep -rn --max-count 5 build src", false),
        ("grep -rn -e build src", false),
        ("grep -rn --regexp=build src", false),
        ("grep -rn --regexp build src", false),
        ("grep -rn -A 3 build src", false),
        ("grep -rn --exclude-dir=node_modules build src", false),
        ("grep -rn foo src > build/out.txt", false),
        ("grep -rn foo src >> build/out.txt", false),
        ("grep -rn foo src >build/out.txt", false),
        ("grep -rn foo src 2> target/err.log", false),
        ("grep -rn foo src 2>target/err.log", false),
        ("grep -rn foo < build/input.txt", false),
        ("grep -rn foo src 2>&1", false),
        ("grep -rn foo -m 5 build src", true),
        ("grep -rn foo build", true),
        ("grep -rn -e foo build src", true),
        ("grep -rn foo build > out.txt", true),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rg_refuses_only_the_directories_its_words_scan() {
    assert_verdicts(&[
        ("rg -t py dist src", false),
        ("rg --type py dist src", false),
        ("rg -g '!build' foo src", false),
        ("rg --glob build foo src", false),
        ("rg -T build foo src", false),
        ("rg -j 2 foo src", false),
        ("rg -m 5 foo src", false),
        ("rg -e build src", false),
        ("rg --files src", false),
        ("rg --files -g '!build' src", false),
        ("rg -t py dist build src", true),
        ("rg foo build", true),
        ("rg --files src/build", true),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fd_refuses_only_the_directories_its_words_scan() {
    assert_verdicts(&[
        ("fd -E target foo src", false),
        ("fd --exclude build foo src", false),
        ("fd -e rs -t f foo src", false),
        ("fd --max-depth 2 foo src", false),
        ("fd -d 2 foo src", false),
        ("fd foo src", false),
        ("fd build src", false),
        ("fd foo build", true),
        ("fd foo src/build", true),
        ("fd -E target foo build src", true),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tree_refuses_only_the_directories_its_words_scan() {
    assert_verdicts(&[
        ("tree -I node_modules src", false),
        ("tree --ignore-case -L 2 src", false),
        ("tree -L 2 -P '*.rs' src", false),
        ("tree src", false),
        ("tree src/node_modules", true),
        ("tree -I node_modules src/build", true),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn du_refuses_only_the_directories_its_words_scan() {
    assert_verdicts(&[
        ("du -d 1 src", false),
        ("du --max-depth 1 src", false),
        ("du -B 512 src", false),
        ("du --exclude build src", false),
        ("du -I node_modules src", false),
        ("du src", false),
        ("du src/node_modules", true),
        ("du -d 1 src/build", true),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ag_refuses_only_the_directories_its_words_scan() {
    assert_verdicts(&[
        ("ag -G '\\.rs$' foo src", false),
        ("ag --ignore build foo src", false),
        ("ag -m 5 foo src", false),
        ("ag -m 5 build src", false),
        ("ag foo src", false),
        ("ag foo src/build", true),
        ("ag -G build foo node_modules src", true),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commands_see_the_service_environment_with_forced_variables() {
    let mut facts = platform(&[
        ("FORCE_COLOR", "1"),
        ("DIM_SERVICE_MARK", "kept"),
        ("DIM_HIDDEN_MARK", "synthetic-hidden"),
    ])
    .await;
    facts.execution = Some(Arc::new(ExecutionSettings::fixed(Switches {
        sandbox: false,
        network: false,
        strict: false,
        env: vec!["DIM_SERVICE_MARK".into()],
    })));
    let harness = Harness::new(facts, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[
                ("exec", json!({"command": "env"})),
                ("exec", json!({"command": "env", "runInBackground": true})),
            ],
        )
        .await;
    let events = until(&session, "background env", |events| {
        !ended(events).is_empty() && tool_results(events) >= 1
    })
    .await;
    let foreground = text(&results(&events)[0]).to_owned();
    let background = &ended(&events)[0].1.result;
    let path = text(background)
        .strip_prefix("Output saved to: ")
        .and_then(|rest| rest.lines().next())
        .unwrap()
        .to_owned();
    for output in [foreground, std::fs::read_to_string(path).unwrap()] {
        for forced in [
            "TERM=dumb",
            "NO_COLOR=1",
            "PAGER=cat",
            "GIT_PAGER=cat",
            "GH_PAGER=cat",
        ] {
            assert!(
                output.lines().any(|line| line == forced),
                "{forced}: {output}"
            );
        }
        assert!(output.contains("DIM_SERVICE_MARK=kept"), "{output}");
        assert!(!output.contains("DIM_HIDDEN_MARK"), "{output}");
        assert!(!output.contains("FORCE_COLOR"));
    }
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeout_and_cancellation_release_the_whole_tree_before_the_result() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let pid_file = harness.cwd.join("timeout.pid");
    let command = format!("sh -c 'sleep 100 & echo $! > {}; wait'", pid_file.display());
    harness
        .run(
            &session,
            &[("exec", json!({ "command": command, "timeoutMs": 1000 }))],
        )
        .await;
    let pid = pid_in(&pid_file).await;
    assert!(alive(&pid));
    let events = until(&session, "timeout", |events| tool_results(events) == 1).await;
    let result = &results(&events)[0];
    assert!(
        text(result).ends_with("Command timed out."),
        "{}",
        text(result)
    );
    assert_eq!(
        result.effects,
        Some(vec![ToolEffect::CommandRun {
            command: command.clone(),
            exit_code: None,
            signal: None,
        }]),
        "the tool stopped the command and observed no exit"
    );
    assert!(!alive(&pid));

    session.idle("main").await.unwrap();
    let pid_file = harness.cwd.join("cancel.pid");
    let command = format!("sh -c 'sleep 100 & echo $! > {}; wait'", pid_file.display());
    harness
        .run(&session, &[("exec", json!({"command": command}))])
        .await;
    let pid = pid_in(&pid_file).await;
    session.stop("main", "user stop".into()).await.unwrap();
    let events = until(&session, "cancel", |events| tool_results(events) == 2).await;
    assert!(!alive(&pid));
    assert!(text(&results(&events)[1]).contains("Command cancelled."));
    assert_eq!(
        results(&events)[1].effects,
        Some(vec![ToolEffect::CommandRun {
            command: command.clone(),
            exit_code: None,
            signal: None,
        }]),
        "a command that started is declared however it ended"
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

const DRAIN_BYTES: usize = 40_000;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_command_reaches_the_digest_without_an_exit_status() {
    let harness = Harness::new_compacting(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let started = harness.cwd.join("cancel-started");
    let command = format!(
        "awk 'BEGIN {{ for (i = 0; i < 4000; i++) printf \"y\" }}'; echo started > {}; sleep 100",
        started.display()
    );
    harness
        .run(&session, &[("exec", json!({"command": command}))])
        .await;
    for _ in 0..500 {
        if started.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(started.exists(), "the command started before the stop");
    session.stop("main", "user stop".into()).await.unwrap();
    let events = until(&session, "cancel", |events| tool_results(events) == 1).await;
    let declared = ToolEffect::CommandRun {
        command: command.clone(),
        exit_code: None,
        signal: None,
    };
    assert!(text(&results(&events)[0]).contains("Command cancelled."));
    assert_eq!(results(&events)[0].effects, Some(vec![declared.clone()]));

    session
        .submit("x".repeat(8_000), InputMode::Queue, "main")
        .await
        .unwrap();
    session.idle("main").await.unwrap();
    let (compaction, events) = compaction_support::compact_now(&session).await;
    let (entries, replacement) = compaction_support::digest(&events, compaction);
    let entries = entries.expect("the digest lists the cancelled command");
    assert!(!entries.dropped);
    assert_eq!(entries.entries.len(), 1, "{:?}", entries.entries);
    let ToolEffect::CommandRun {
        command: listed,
        exit_code,
        signal,
    } = &entries.entries[0]
    else {
        panic!("a command entry: {:?}", entries.entries[0])
    };
    let kept = command
        .char_indices()
        .nth(200)
        .map_or(command.clone(), |(index, _)| {
            format!("{}…", &command[..index])
        });
    assert_eq!(
        listed, &kept,
        "the digest lists the command cut at 200 characters"
    );
    assert_eq!(
        (exit_code, signal),
        (&None, &None),
        "no exit status was seen"
    );
    let rendered = compaction_support::message_text(&replacement[1]);
    assert!(
        rendered.contains("ran exit not observed: awk 'BEGIN {"),
        "{rendered}"
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exec_results_declare_the_command_they_started() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[
                ("exec", json!({ "command": "echo declared" })),
                ("exec", json!({ "command": "exit 7" })),
            ],
        )
        .await;
    let events = until(&session, "effects", |events| tool_results(events) == 1).await;
    let schema = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ModelCall(data) => data
                .request
                .tools
                .as_ref()?
                .iter()
                .find(|tool| tool.name == "exec")
                .map(|tool| serde_json::to_value(&tool.input_schema).unwrap()),
            _ => None,
        })
        .unwrap();
    assert_eq!(schema["required"], json!(["command", "title"]));
    assert_eq!(schema["properties"]["title"]["minLength"], 1);
    assert!(schema["properties"]["title"].get("pattern").is_none());
    let declared = results(&events);
    assert_eq!(
        declared[0].effects,
        Some(vec![ToolEffect::CommandRun {
            command: "echo declared".into(),
            exit_code: Some(0),
            signal: None,
        }])
    );
    assert_eq!(
        declared[1].effects,
        Some(vec![ToolEffect::CommandRun {
            command: "exit 7".into(),
            exit_code: Some(7),
            signal: None,
        }]),
        "a non-zero exit is an error result that still declares the exit"
    );
    assert_eq!(declared[1].is_error, Some(true));

    harness
        .run(
            &session,
            &[("exec", json!({ "command": "sleep 1 & wait" }))],
        )
        .await;
    let events = until(&session, "refused", |events| tool_results(events) == 2).await;
    let refused = &results(&events)[2];
    assert_eq!(
        refused.structured_content.as_ref().unwrap()["code"],
        "exec_invalid_request"
    );
    assert_eq!(
        refused.effects, None,
        "a command that never started declares nothing"
    );
    for title in [
        json!(""),
        json!("  "),
        json!("two\nlines"),
        json!("trailing\n"),
        json!("two\rlines"),
        json!("two\u{0085}lines"),
        json!("two\u{2028}lines"),
        json!("two\u{2029}lines"),
        json!(null),
        json!(7),
    ] {
        harness.run(&session, &[("exec", json!({"command":"touch invalid-title-started", "title":title, "runInBackground":true}))]).await;
        session.idle("main").await.unwrap();
        let events = local_events(&session).await;
        let returned = results(&events);
        let refused = returned.last().unwrap();
        assert_eq!(
            refused.structured_content.as_ref().unwrap()["code"],
            "exec_invalid_request"
        );
        assert_eq!(refused.effects, None);
        assert!(!harness.cwd.join("invalid-title-started").exists());
        assert_eq!(count(&events, "exec/started"), 0);
    }
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exec_reads_background_markers_by_shell_syntax() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[
                ("exec", json!({ "command": "cat <<'PY'\nmask = a & b\nPY" })),
                ("exec", json!({ "command": "echo hi # a & b" })),
                (
                    "exec",
                    json!({ "command": "echo \"$(sleep 1 > /dev/null &)\"" }),
                ),
            ],
        )
        .await;
    let events = until(&session, "markers", |events| tool_results(events) == 1).await;
    let results = results(&events);
    assert_eq!(text(&results[0]).trim_end(), "mask = a & b");
    assert_eq!(results[0].is_error, None, "{}", text(&results[0]));
    assert_eq!(text(&results[1]).trim_end(), "hi");
    assert_eq!(results[1].is_error, None);
    assert_eq!(code(&results[2]), Some("exec_invalid_request"));
    assert!(
        text(&results[2]).contains(
            "exec manages background tasks; remove shell background markers such as & and set runInBackground to true when the result can be handled later. The & at line 1, column 29 starts a background job."
        ),
        "{}",
        text(&results[2])
    );
    assert_eq!(results[2].effects, None, "a refusal starts no command");
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sandboxed_background_commands_share_session_temporary_directory_until_session_close() {
    use dim_agent_capabilities::host_platform::SandboxBackend;
    use std::os::unix::fs::PermissionsExt;

    let cwd = scratch("sandbox");
    let mut facts = platform(&[]).await;
    facts.home = cwd.clone();
    facts.env = vec![
        ("HOME".into(), cwd.clone().into_os_string()),
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("TMPDIR".into(), "/unavailable".into()),
    ];
    facts.execution = Some(Arc::new(ExecutionSettings::fixed(Switches {
        sandbox: true,
        ..Default::default()
    })));
    let host = platform_testing::platform_with(facts);
    if !matches!(host.sandbox_backend(), SandboxBackend::Available) {
        return;
    }
    let harness = Harness::with_platform(test_platform(host), Hook::None, cwd).await;
    let mut config = harness.config();
    config.permission_policy = dim_agent_runtime::PermissionPolicy {
        preset: dim_agent_runtime::PermissionPreset::WorkspaceWrite,
        allowed_tools: vec!["exec".into()],
        ..Default::default()
    };
    let session = harness
        .agent
        .create_session(config, Default::default())
        .await
        .unwrap();
    let start = |id| {
        let command = format!(
            r#"set -e
file=$(mktemp)
test "${{file%/*}}" = "$TMPDIR"
cat > "$file" <<EOF
{id}
EOF
echo "$file" > {id}.path
touch {id}.ready
while [ ! -f release ]; do sleep 0.05; done
test "$(cat "$file")" = {id}"#
        );
        (
            "exec",
            json!({"command": command, "runInBackground": true, "timeoutMs": 20000}),
        )
    };
    harness.run(&session, &[start(1), start(2)]).await;
    let events = until(&session, "both handoffs", |events| {
        results(events).len() == 2
    })
    .await;
    for result in results(&events) {
        assert!(
            text(&result).starts_with("Command started in background"),
            "{result:?}"
        );
    }
    let resolve_host_dir = |sandbox_file: &Path| -> PathBuf {
        let parent = sandbox_file.parent().unwrap();
        #[cfg(target_os = "macos")]
        {
            parent.to_path_buf()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let session_dir = parent
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("dim-s-")
                .unwrap();
            let file_name = sandbox_file.file_name().unwrap();
            let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
            std::fs::read_dir(&base)
                .unwrap()
                .flatten()
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.starts_with("dim-s-"))
                })
                .filter_map(|root| std::fs::read_dir(root.path()).ok())
                .flatten()
                .flatten()
                .map(|instance| instance.path().join(session_dir))
                .find(|candidate| candidate.join(file_name).is_file())
                .unwrap_or_else(|| {
                    panic!(
                        "could not locate host session temp dir for {}",
                        sandbox_file.display()
                    )
                })
        }
    };
    let mut sandbox_dirs = Vec::new();
    let mut directories = Vec::new();
    let mut file_names = Vec::new();
    for id in [1, 2] {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !harness.cwd.join(format!("{id}.ready")).exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let path = std::fs::read_to_string(harness.cwd.join(format!("{id}.path"))).unwrap();
        let file = Path::new(path.trim());
        let file_name = file.file_name().unwrap().to_os_string();
        let directory = resolve_host_dir(file);
        assert_eq!(
            directory.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::read_to_string(directory.join(&file_name)).unwrap(),
            format!("{id}\n")
        );
        sandbox_dirs.push(file.parent().unwrap().to_path_buf());
        directories.push(directory);
        file_names.push(file_name);
    }
    assert_eq!(sandbox_dirs[0], sandbox_dirs[1]);
    assert_eq!(directories[0], directories[1]);
    assert_ne!(file_names[0], file_names[1]);
    std::fs::write(harness.cwd.join("release"), "").unwrap();
    let events = until(&session, "both exits", |events| ended(events).len() == 2).await;
    for (_, end) in ended(&events) {
        assert_eq!(end.status, ExecStatus::Completed);
    }
    let shared_dir = &directories[0];
    assert!(
        shared_dir.is_dir(),
        "session TMPDIR must persist after background commands exit while Session stays open"
    );
    for (id, file_name) in [1, 2].into_iter().zip(&file_names) {
        assert_eq!(
            std::fs::read_to_string(shared_dir.join(file_name)).unwrap(),
            format!("{id}\n")
        );
    }
    session.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while shared_dir.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn background_completion_is_recorded_once_and_wakes_with_a_bounded_notice() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let command =
        "sleep 1; awk 'BEGIN { for (i=0; i<200000; i++) printf \"z\" }'; echo tail-marker";
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({ "command": command, "title": "Generate output", "runInBackground": true }),
            )],
        )
        .await;
    let events = until(&session, "wake", |events| !notifications(events).is_empty()).await;
    let started: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some((event.sequence, data.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1);
    let (started_at, data) = &started[0];
    assert_eq!(data.title.as_deref(), Some("Generate output"));
    assert_eq!(data.description, command);
    let result_at = events
        .iter()
        .find(|event| event.kind.key() == "step/tool-result")
        .unwrap()
        .sequence;
    assert!(*started_at < result_at);
    assert_eq!(
        results(&events)[0].effects,
        Some(vec![ToolEffect::CommandRun {
            command: command.into(),
            exit_code: None,
            signal: None,
        }]),
        "the handoff observed that the command started and nothing more"
    );
    let running = text(&results(&events)[0]).to_owned();
    assert!(running.starts_with("Command started in background.\nTask ID: "));
    assert!(running.contains(&format!("Task ID: {}", data.task_id)));
    assert!(running.contains(&format!("Output: {}", data.output_path)));
    assert!(
        running.contains(
            "Await completion with wait({\"taskId\":\"<Task ID>\"}) or stop with exec_stop({\"taskId\":\"<Task ID>\"}); this is not a Collaboration agentId."
        ),
        "{running}"
    );

    let ends = ended(&events);
    assert_eq!(ends.len(), 1);
    let (end_event, end) = &ends[0];
    assert_eq!(end.status, ExecStatus::Completed);
    assert_eq!(
        notifications(&events),
        vec![(data.task_id.clone(), end_event.id.clone())]
    );
    let wake = events
        .iter()
        .find(|event| {
            matches!(&event.kind, EventKind::InputMessage(input) if !input.blocks.is_empty())
        })
        .unwrap();
    assert!(wake.sequence > end_event.sequence);
    let EventKind::InputMessage(input) = &wake.kind else {
        unreachable!()
    };
    assert_eq!(input.mode, Some(InputMode::Steer));
    let [InputBlock::Raw { text: notice, .. }] = input.blocks.as_slice() else {
        panic!("{input:?}");
    };
    assert!(notice.contains("[Preview truncated at 16 KiB.]"));
    assert!(notice.len() < 16 * 1024 + 1024);
    assert!(text(&end.result).contains(&format!("Output saved to: {}", data.output_path)));
    let structured = end
        .result
        .structured_content
        .as_ref()
        .expect("a finished result");
    let preview = structured["preview"].as_str().expect("the final preview");
    assert!(preview.ends_with("tail-marker\n"), "{preview:?}");
    assert_eq!(structured["previewTruncated"], true);
    let shown = text(&end.result)
        .split_once("\nPreview:\n")
        .expect("the result shows its preview")
        .1;
    assert_eq!(preview, shown, "the field and the content show one preview");
    let full = std::fs::read_to_string(&data.output_path).unwrap();
    assert_eq!(full.len(), 200_000 + "tail-marker\n".len());
    until(&session, "woken turn", |events| {
        count(events, "turn/end") == 2
    })
    .await;
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_background_result_carries_its_whole_short_preview_or_an_empty_one() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command": "printf 'short output\\n'", "runInBackground": true}),
            )],
        )
        .await;
    let events = until(&session, "short end", |events| ended(events).len() == 1).await;
    let (_, end) = &ended(&events)[0];
    let structured = end.result.structured_content.as_ref().unwrap();
    assert_eq!(structured["preview"], "short output\n");
    assert_eq!(structured["previewTruncated"], false);

    harness
        .run(
            &session,
            &[("exec", json!({"command": "true", "runInBackground": true}))],
        )
        .await;
    let events = until(&session, "empty end", |events| ended(events).len() == 2).await;
    let (_, end) = &ended(&events)[1];
    let structured = end.result.structured_content.as_ref().unwrap();
    assert_eq!(structured["preview"], "");
    assert_eq!(structured["previewTruncated"], false);
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_model_stops_its_detached_exec_and_keeps_an_already_ended_result() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let pid_file = harness.cwd.join("model-stop.pid");
    harness.run(&session, &[("exec", json!({"command":format!("sh -c 'sleep 100 & echo $! > {}; wait'", pid_file.display()),"runInBackground":true,"timeoutMs":-1}))]).await;
    let events = until(&session, "detached task", |events| {
        count(events, "turn/end") == 1
    })
    .await;
    let task = task_of(&results(&events)[0]);
    assert!(text(&results(&events)[0]).contains("exec_stop"));
    let pid = pid_in(&pid_file).await;
    harness
        .run(&session, &[("exec_stop", json!({"taskId":task}))])
        .await;
    let events = until(&session, "model stop", |events| results(events).len() == 2).await;
    let stopped = &results(&events)[1];
    assert_ne!(stopped.is_error, Some(true));
    let terminal: ExecEndedData = serde_json::from_str(text(stopped)).unwrap();
    assert_eq!(terminal.task_id, task);
    assert_eq!(terminal.status, ExecStatus::Cancelled);
    assert!(!alive(&pid));
    assert_eq!(ended(&events).len(), 1);
    session.idle("main").await.unwrap();
    harness
        .run(
            &session,
            &[("exec_stop", json!({"taskId":"member-session"}))],
        )
        .await;
    let events = until(&session, "invalid target", |events| {
        results(events).len() == 3
    })
    .await;
    assert_eq!(code(&results(&events)[2]), Some("exec_task_unknown"));
    assert!(text(&results(&events)[2]).contains("No command was stopped"));
    assert_eq!(ended(&events).len(), 1);
    session.idle("main").await.unwrap();
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command":"echo already-done","runInBackground":true}),
            )],
        )
        .await;
    let events = until(&session, "completed command", |events| {
        ended(events).len() == 2
    })
    .await;
    let completed = ended(&events)[1].1.clone();
    assert_eq!(completed.status, ExecStatus::Completed);
    session.idle("main").await.unwrap();
    harness
        .run(
            &session,
            &[("exec_stop", json!({"taskId":completed.task_id}))],
        )
        .await;
    let events = until(&session, "already ended stop", |events| {
        results(events).len() == 5
    })
    .await;
    let again: ExecEndedData = serde_json::from_str(text(&results(&events)[4])).unwrap();
    assert_eq!(again, completed);
    assert_eq!(ended(&events).len(), 2);
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_and_completion_settle_once_in_dispatch_order() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let pid_file = harness.cwd.join("bg.pid");
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({
                    "command": format!("sh -c 'sleep 100 & echo $! > {}; wait'", pid_file.display()),
                    "runInBackground": true,
                    "timeoutMs": -1
                }),
            )],
        )
        .await;
    let events = until(&session, "start", |events| count(events, "turn/end") == 1).await;
    let task = task_of(&results(&events)[0]);
    let pid = pid_in(&pid_file).await;
    let background = session
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap();
    let (first, second) =
        tokio::join!(background.stop(task.clone()), background.stop(task.clone()));
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first, second);
    assert_eq!(first.status, ExecStatus::Cancelled);
    assert!(text(&first.result).contains("Command cancelled by user."));
    assert!(!alive(&pid));
    assert!(matches!(
        background.stop("exec-unknown".into()).await,
        Err(workspace_tools::background::TaskError::Unknown)
    ));

    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command": "echo quick", "runInBackground": true}),
            )],
        )
        .await;
    let events = until(&session, "quick", |events| {
        ended(events).len() == 2 && results(events).len() >= 2
    })
    .await;
    let quick = task_of(&results(&events)[1]);
    until(&session, "quick wake", |events| {
        notifications(events).iter().any(|(task, _)| *task == quick)
    })
    .await;
    let adopted = background.stop(quick.clone()).await.unwrap();
    assert_eq!(adopted.status, ExecStatus::Completed);
    let events = events_after_idle(&session).await;
    assert_eq!(ended(&events).len(), 2);
    assert_eq!(
        notifications(&events)
            .into_iter()
            .map(|(task, _)| task)
            .collect::<Vec<_>>(),
        vec![quick]
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

async fn events_after_idle(session: &Session) -> Vec<Arc<AgentEvent>> {
    session.idle("main").await.unwrap();
    local_events(session).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_stop_keeps_background_work_and_its_wake_starts_a_turn() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[
                (
                    "exec",
                    json!({"command": "while [ ! -f finish-after-stop ]; do sleep 0.01; done; echo survived", "runInBackground": true}),
                ),
                ("wait", json!({"timeoutMs": 60000})),
            ],
        )
        .await;
    until(&session, "started", |events| {
        count(events, "exec/started") == 1
    })
    .await;
    session.stop("main", "user stop".into()).await.unwrap();
    std::fs::write(harness.cwd.join("finish-after-stop"), "").unwrap();
    let events = until(&session, "wake", |events| !notifications(events).is_empty()).await;
    let (_, end) = &ended(&events)[0];
    assert_eq!(end.status, ExecStatus::Completed);
    assert!(text(&end.result).contains("survived"));
    until(&session, "woken turn", |events| {
        count(events, "turn/end") == 2
    })
    .await;
    session.idle("main").await.unwrap();
    assert_eq!(count(&local_events(&session).await, "turn/start"), 2);
    harness
        .run(&session, &[("wait", json!({"timeoutMs": 300}))])
        .await;
    let events = until(&session, "later wait", |events| tool_results(events) == 2).await;
    let wait = results(&events).pop().unwrap();
    assert_eq!(
        wait.structured_content.as_ref().unwrap()["reason"],
        "timeout",
        "{}",
        text(&wait)
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

fn sleeper(pid_file: &Path) -> Value {
    json!({
        "command": format!("sh -c 'sleep 100 & echo $! > {}; wait'", pid_file.display()),
        "runInBackground": true,
        "timeoutMs": -1
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_a_branch_cancels_only_its_tasks_without_a_wake() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let main_pid = harness.cwd.join("main.pid");
    harness.run(&session, &[("exec", sleeper(&main_pid))]).await;
    until(&session, "main start", |events| {
        count(events, "turn/end") == 1
    })
    .await;
    let main = pid_in(&main_pid).await;
    assert!(alive(&main));
    let child = session
        .branch(
            "main".into(),
            session.sequence("main").unwrap(),
            BranchOptions {
                prompt: "child".into(),
                source: BranchSource::Host {
                    operation_id: "fork".into(),
                },
                title: None,
            },
        )
        .await
        .unwrap();
    session.idle(&child).await.unwrap();
    let child_pid = harness.cwd.join("child.pid");
    harness.model.push(&[("exec", sleeper(&child_pid))]);
    session
        .submit("go".into(), InputMode::Queue, &child)
        .await
        .unwrap();
    let pid = pid_in(&child_pid).await;
    session.idle(&child).await.unwrap();
    let timeline = harness.seen.timeline(&child);
    session.line_of(&child).unwrap().close().await.unwrap();
    assert!(!alive(&pid));
    let child_events = timeline_events(&timeline, TimelineQueryScope::Branch, ..)
        .await
        .unwrap();
    let ends = ended(&child_events);
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].1.status, ExecStatus::Cancelled);
    assert!(notifications(&child_events).is_empty());
    assert!(alive(&main));
    assert!(ended(&local_events(&session).await).is_empty());
    session.close().await.unwrap();
    assert!(!alive(&main));
    let ends = ended(
        &timeline_events(
            &harness.seen.timeline("main"),
            TimelineQueryScope::Branch,
            ..,
        )
        .await
        .unwrap(),
    );
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].1.status, ExecStatus::Cancelled);
    harness.shutdown().await;
}

async fn stored(harness: &Harness, session_id: &str, kinds: Vec<EventKind>) -> Vec<String> {
    let key = TimelineKey {
        session_id: session_id.into(),
        branch_id: "main".into(),
    };
    let mut sequence = harness.store.head(&key).await.unwrap();
    let mut ids = vec![];
    for kind in kinds {
        sequence += 1;
        let event = Arc::new(AgentEvent {
            id: uuid::Uuid::new_v4().to_string(),
            sequence,
            create_at: 0,
            tags: None,
            parent_call_id: None,
            kind,
        });
        ids.push(event.id.clone());
        let (sent, committed) = tokio::sync::oneshot::channel();
        harness
            .store
            .append(
                key.clone(),
                vec![StoredEvent {
                    event,
                    trace: None,
                    batch_end: sequence,
                }],
                Box::new(move |result| {
                    let _ = sent.send(result);
                }),
            )
            .unwrap();
        committed.await.unwrap().unwrap();
    }
    ids
}

async fn unload_once_released(session: &Session) {
    for _ in 0..500 {
        if session.unload_if_idle().await.unwrap() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the idle Session was never released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_unload_waits_for_tasks_and_a_restart_wakes_for_every_unreported_end() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let go = harness.cwd.join("unload.go");
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({
                    "command": format!("while [ ! -f {} ]; do sleep 0.01; done", go.display()),
                    "runInBackground": true, "timeoutMs": -1,
                }),
            )],
        )
        .await;
    session.idle("main").await.unwrap();
    let events = local_events(&session).await;
    let task = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some(&data.task_id),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        session
            .line("main")
            .and_then(|owner| owner.service::<BackgroundExec>())
            .unwrap()
            .output(task.to_owned())
            .await
            .unwrap(),
        ""
    );
    assert!(!session.unload_if_idle().await.unwrap());
    std::fs::write(&go, "").unwrap();
    let events = until(&session, "woken turn", |events| {
        count(events, "turn/end") == 2
    })
    .await;
    let (reported, end) = ended(&events).remove(0);
    assert_eq!(end.status, ExecStatus::Completed);
    session.idle("main").await.unwrap();
    unload_once_released(&session).await;
    let id = session.id().to_owned();
    let orphan_path = harness.output_root.join("exec-orphan.log");
    std::fs::write(&orphan_path, "partial\n").unwrap();
    let started = |task_id: &str, output_path: &str| {
        EventKind::ExecStarted(ExecStartedData {
            turn_id: "t".into(),
            request_id: "r".into(),
            call_id: "c".into(),
            task_id: task_id.into(),
            description: task_id.into(),
            title: None,
            output_path: output_path.into(),
            env: None,
        })
    };
    let lost = stored(
        &harness,
        &id,
        vec![
            started("exec-orphan", &orphan_path.to_string_lossy()),
            started(
                "exec-lost",
                &harness.output_root.join("exec-lost.log").to_string_lossy(),
            ),
            EventKind::ExecEnded(ExecEndedData {
                task_id: "exec-lost".into(),
                status: ExecStatus::Completed,
                result: ToolResult::text("lost result"),
            }),
        ],
    )
    .await
    .pop()
    .unwrap();

    let restored = harness
        .agent
        .restore_session(id, Default::default())
        .await
        .unwrap();
    let events = until(&restored, "recovery", |events| {
        ended(events).len() == 3 && notifications(events).len() == 3
    })
    .await;
    let ends = ended(&events);
    for task in ["exec-orphan", "exec-lost"] {
        assert!(matches!(
            restored
                .line("main")
                .and_then(|owner| owner.service::<BackgroundExec>())
                .unwrap()
                .output(task.to_owned())
                .await,
            Err(workspace_tools::background::TaskError::Unknown)
        ));
    }
    let (orphan_event, orphan) = &ends[2];
    assert_eq!(orphan.task_id, "exec-orphan");
    assert_eq!(orphan.status, ExecStatus::Failed);
    assert!(text(&orphan.result).contains(&format!(
        "Background task exec-orphan did not survive a restart of its owner; its final result is unknown. Output so far: {}.",
        orphan_path.display()
    )));
    let recovered = orphan.result.structured_content.as_ref().unwrap();
    assert!(
        !recovered.contains_key("preview") && !recovered.contains_key("previewTruncated"),
        "a recovered end has no final output to preview"
    );
    let page = restored
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap()
        .output_page("exec-orphan".into(), 0, 64)
        .await
        .unwrap();
    assert_eq!(page.text, "partial\n");
    assert_eq!(page.bytes, 8);
    assert!(page.next_cursor.is_none());
    assert!(!page.truncated);
    std::fs::write(&orphan_path, [0xe2, 0x82]).unwrap();
    let partial = restored
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap()
        .output_page("exec-orphan".into(), 0, 64)
        .await
        .unwrap();
    assert_eq!(partial.text, "");
    assert_eq!(partial.bytes, 0);
    assert!(partial.next_cursor.is_none());
    assert!(matches!(
        restored
            .line("main")
            .and_then(|owner| owner.service::<BackgroundExec>())
            .unwrap()
            .output_page("exec-lost".into(), 0, 64)
            .await,
        Err(OutputPageError::Unavailable)
    ));
    restored.idle("main").await.unwrap();
    let mut woken: Vec<_> = notifications(&local_events(&restored).await)
        .into_iter()
        .map(|(_, result_event_id)| result_event_id)
        .collect();
    woken.sort();
    let mut expected = vec![reported.id.clone(), lost, orphan_event.id.clone()];
    expected.sort();
    assert_eq!(woken, expected);
    let settled = restored
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap()
        .stop("exec-orphan".into())
        .await
        .unwrap();
    assert_eq!(settled.status, ExecStatus::Failed);
    restored.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn output_page_advances_by_served_bytes_past_a_partial_character() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({
                    "command": "while [ ! -f go ]; do sleep 0.01; done; printf 'alpha\\n'; sleep 100",
                    "runInBackground": true, "timeoutMs": -1,
                }),
            )],
        )
        .await;
    let events = until(&session, "exec/started", |events| {
        events
            .iter()
            .any(|event| matches!(event.kind, EventKind::ExecStarted(_)))
    })
    .await;
    let (task_id, output_path) = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some((data.task_id.clone(), data.output_path.clone())),
            _ => None,
        })
        .unwrap();
    session.idle("main").await.unwrap();
    let background = session
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap();
    std::fs::write(harness.cwd.join("go"), b"go").unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let page = background
                .output_page(task_id.clone(), 0, 64)
                .await
                .unwrap();
            if page.text == "alpha\n" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&output_path)
        .unwrap();
    file.write_all(&[0xc3]).unwrap();
    drop(file);
    let partial = background
        .output_page(task_id.clone(), 0, 64)
        .await
        .unwrap();
    assert_eq!(partial.text, "alpha\n");
    assert_eq!(partial.bytes, 6);
    assert_eq!(partial.next_cursor, None);
    let full = background.output_page(task_id.clone(), 0, 4).await.unwrap();
    assert_eq!(full.text, "alph");
    assert_eq!(full.bytes, 4);
    assert_eq!(full.next_cursor, Some(4));
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&output_path)
        .unwrap();
    file.write_all(&[0xa9]).unwrap();
    drop(file);
    let split = background.output_page(task_id.clone(), 0, 7).await.unwrap();
    assert_eq!(split.text, "alpha\n");
    assert_eq!(split.bytes, 6);
    assert_eq!(split.next_cursor, Some(split.bytes));
    let completed = background
        .output_page(task_id.clone(), split.bytes, 64)
        .await
        .unwrap();
    assert_eq!(completed.text, "é");
    assert_eq!(completed.bytes, 2);
    assert_eq!(completed.next_cursor, None);
    let end = background
        .output_page(task_id.clone(), split.bytes + completed.bytes, 64)
        .await
        .unwrap();
    assert_eq!(end.text, "");
    assert_eq!(end.bytes, 0);
    assert_eq!(end.next_cursor, None);
    assert_eq!(
        background.stop(task_id.clone()).await.unwrap().status,
        ExecStatus::Cancelled
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn running_tasks_hold_the_session_until_the_last_one_ends() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let stopped_file = harness.cwd.join("stopped.pid");
    let failing_go = harness.cwd.join("failing.go");
    let failing = json!({
        "command": format!("while [ ! -f {} ]; do sleep 0.01; done; exit 3", failing_go.display()),
        "runInBackground": true,
        "timeoutMs": -1
    });
    harness
        .run(
            &session,
            &[("exec", sleeper(&stopped_file)), ("exec", failing)],
        )
        .await;
    let events = until(&session, "start", |events| count(events, "turn/end") == 1).await;
    let stopped = task_of(&results(&events)[0]);
    session.idle("main").await.unwrap();
    assert!(!session.unload_if_idle().await.unwrap());
    let background = session
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap();
    assert_eq!(
        background.stop(stopped.clone()).await.unwrap().status,
        ExecStatus::Cancelled
    );
    session.idle("main").await.unwrap();
    assert!(!session.unload_if_idle().await.unwrap());
    std::fs::write(&failing_go, "").unwrap();
    let events = until(&session, "woken turn", |events| {
        count(events, "turn/end") == 2
    })
    .await;
    let statuses: Vec<_> = ended(&events).iter().map(|(_, end)| end.status).collect();
    assert_eq!(statuses, vec![ExecStatus::Cancelled, ExecStatus::Failed]);
    session.idle("main").await.unwrap();
    unload_once_released(&session).await;
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reload_or_a_closing_session_refuses_a_start_and_leaves_no_hold() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let (running_file, late_file) = (
        harness.cwd.join("running.pid"),
        harness.cwd.join("late.pid"),
    );
    harness
        .run(&session, &[("exec", sleeper(&running_file))])
        .await;
    until(&session, "start", |events| count(events, "turn/end") == 1).await;
    let running = pid_in(&running_file).await;
    let mut held = testing::hold_start(&harness.output_root.join(session.id()));
    harness
        .run(&session, &[("exec", sleeper(&late_file))])
        .await;
    held.arrived().await;
    let late = pid_in(&late_file).await;
    harness
        .seen
        .restart_background("main", session.line_of("main").unwrap().diagnostics())
        .await
        .unwrap();
    assert!(!alive(&running));
    drop(held);
    let events = until(&session, "refused start", |events| {
        count(events, "turn/end") == 2
    })
    .await;
    assert!(!alive(&late));
    assert_eq!(count(&events, "exec/started"), 1);
    let ends = ended(&events);
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].1.status, ExecStatus::Cancelled);
    assert_eq!(code(&results(&events)[1]), Some("background_start_failed"));
    session.idle("main").await.unwrap();
    assert!(session.unload_if_idle().await.unwrap());

    let session = harness.session().await;
    let pid_file = harness.cwd.join("closing.pid");
    let mut held = testing::hold_start(&harness.output_root.join(session.id()));
    harness.run(&session, &[("exec", sleeper(&pid_file))]).await;
    held.arrived().await;
    let pid = pid_in(&pid_file).await;
    let closing = session.close();
    drop(held);
    closing.await.unwrap();
    assert!(!alive(&pid));
    let events = timeline_events(
        &harness.seen.timeline("main"),
        TimelineQueryScope::Branch,
        ..,
    )
    .await
    .unwrap();
    assert_eq!(count(&events, "exec/started"), 0);
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_exec_started_commit_releases_its_session_hold() {
    use dim_agent_capabilities::workspace_tools::background::{AdoptError, AdoptRequest};
    let harness = Harness::new(platform(&[]).await, Hook::None).await;

    let session = harness.session().await;
    session.idle("main").await.unwrap();
    let close_hold = dim_agent_runtime::testing::hold_close(session.id(), "main");
    harness
        .store
        .fail_next_exec_started
        .store(true, Ordering::SeqCst);
    let background = session
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap();
    let err = background
        .adopt(AdoptRequest {
            turn_id: "t".into(),
            request_id: "r".into(),
            call_id: "c".into(),
            task_id: "exec-failed-commit".into(),
            host_task_id: "host-failed-commit".into(),
            description: "failed commit".into(),
            title: None,
            output_path: harness
                .output_root
                .join(session.id())
                .join("failed.log")
                .to_string_lossy()
                .into_owned(),
            env: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(
            &err,
            AdoptError::Timeline { reason } if reason.contains("injected exec/started failure")
        ),
        "expected injected exec/started failure, got {err:?}"
    );
    assert_eq!(
        session.in_use(),
        None,
        "a failed exec/started commit must release its Session hold before branch teardown"
    );
    drop(close_hold);

    let session = harness.session().await;
    session.idle("main").await.unwrap();
    let mut held = testing::hold_failed_commit(&harness.output_root.join(session.id()));
    harness
        .store
        .fail_next_exec_started
        .store(true, Ordering::SeqCst);
    let background = session
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap();
    let adopt_background = Arc::clone(&background);
    let output_path = harness
        .output_root
        .join(session.id())
        .join("failed-closing.log")
        .to_string_lossy()
        .into_owned();
    let adopt = tokio::spawn(async move {
        adopt_background
            .adopt(AdoptRequest {
                turn_id: "t".into(),
                request_id: "r".into(),
                call_id: "c".into(),
                task_id: "exec-failed-commit-closing".into(),
                host_task_id: "host-failed-commit-closing".into(),
                description: "failed commit while closing".into(),
                title: None,
                output_path,
                env: None,
            })
            .await
    });
    held.arrived().await;
    testing::closing(&background).await;
    drop(held);
    let err = adopt.await.unwrap().unwrap_err();
    assert!(
        matches!(
            &err,
            AdoptError::Timeline { reason } if reason.contains("injected exec/started failure")
        ),
        "expected injected exec/started failure even after fault-triggered close started, got {err:?}"
    );
    assert_eq!(
        session.in_use(),
        None,
        "a failed exec/started commit must release its Session hold"
    );
    let _ = harness.agent.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_end_after_the_branch_close_interrupt_does_not_wake() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    session.idle("main").await.unwrap();
    assert!(session.unload_if_idle().await.unwrap());
    let id = session.id().to_owned();
    stored(
        &harness,
        &id,
        vec![
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t".into(),
                request_id: "r".into(),
                call_id: "c".into(),
                task_id: "exec-late".into(),
                description: "exec-late".into(),
                title: None,
                output_path: "/tmp/exec-late.log".into(),
                env: None,
            }),
            EventKind::StopInterrupt(StopInterruptData {
                reason: "branch closed".into(),
                scope: InterruptScope::Branch,
            }),
            EventKind::ExecEnded(ExecEndedData {
                task_id: "exec-late".into(),
                status: ExecStatus::Completed,
                result: ToolResult::text("finished just before the close"),
            }),
        ],
    )
    .await;
    let restored = harness
        .agent
        .restore_session(id, Default::default())
        .await
        .unwrap();
    restored.idle("main").await.unwrap();
    assert!(notifications(&local_events(&restored).await).is_empty());
    restored.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_generation_can_start_its_first_background_task_after_an_old_close() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    session.idle("main").await.unwrap();
    assert!(session.unload_if_idle().await.unwrap());
    let id = session.id().to_owned();
    stored(
        &harness,
        &id,
        vec![EventKind::StopInterrupt(StopInterruptData {
            reason: "previous generation closed".into(),
            scope: InterruptScope::Branch,
        })],
    )
    .await;
    let restored = harness
        .agent
        .restore_session(id, Default::default())
        .await
        .unwrap();
    let pid_file = harness.cwd.join("new-generation.pid");
    harness
        .run(&restored, &[("exec", sleeper(&pid_file))])
        .await;
    let events = until(&restored, "new background task", |events| {
        count(events, "turn/end") == 1
    })
    .await;
    assert_eq!(count(&events, "exec/started"), 1);
    let task = task_of(&results(&events)[0]);
    assert_eq!(
        restored
            .line("main")
            .and_then(|owner| owner.service::<BackgroundExec>())
            .unwrap()
            .stop(task.clone())
            .await
            .unwrap()
            .status,
        ExecStatus::Cancelled
    );
    restored.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_before_hook_owns_the_task_identity() {
    let harness = Harness::new(platform(&[]).await, Hook::RewriteTask).await;
    let session = harness.session().await;
    let pid_file = harness.cwd.join("hooked.pid");
    harness.run(&session, &[("exec", sleeper(&pid_file))]).await;
    let events = until(&session, "start", |events| count(events, "turn/end") == 1).await;
    let task = task_of(&results(&events)[0]);
    assert!(task.ends_with("-hooked"), "{task}");
    let stopped = session
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap()
        .stop(task.clone())
        .await
        .unwrap();
    assert_eq!(stopped.task_id, task);
    assert_eq!(ended(&events_after_idle(&session).await)[0].1.task_id, task);
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "wall-clock background handoff; run for execution changes"]
async fn a_long_foreground_command_moves_to_the_background_after_30_seconds() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command": "echo early; sleep 31; echo late"}),
            )],
        )
        .await;
    let events = until(&session, "handoff", |events| tool_results(events) == 1).await;
    let running = text(&results(&events)[0]).to_owned();
    assert!(
        running.starts_with("Command still running after 30000ms.\nTask ID: exec-"),
        "{running}"
    );
    assert!(
        running.contains(
            "Await completion with wait({\"taskId\":\"<Task ID>\"}) or stop with exec_stop({\"taskId\":\"<Task ID>\"}); this is not a Collaboration agentId."
        ),
        "{running}"
    );
    assert!(running.ends_with("Preview:\nearly\n"), "{running}");
    let started = events
        .iter()
        .find(|event| event.kind.key() == "exec/started")
        .unwrap()
        .sequence;
    let result = events
        .iter()
        .find(|event| event.kind.key() == "step/tool-result")
        .unwrap()
        .sequence;
    assert!(started < result);
    let events = until(&session, "late", |events| !notifications(events).is_empty()).await;
    assert!(text(&ended(&events)[0].1.result).contains("late"));
    session.close().await.unwrap();
    harness.shutdown().await;
}

fn wait_texts(events: &[Arc<AgentEvent>]) -> Vec<String> {
    results(events)
        .iter()
        .map(|result| text(result).to_owned())
        .filter(|text| text.starts_with("wait"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_publishes_and_accepts_its_exact_timeout_boundaries() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[
                ("wait", json!({"timeoutMs":0})),
                ("wait", json!({"timeoutMs":1.5})),
                ("wait", json!({"timeoutMs":300001})),
            ],
        )
        .await;
    let events = until(&session, "invalid wait timeouts", |events| {
        results(events).len() == 3
    })
    .await;
    assert!(
        results(&events)
            .iter()
            .all(|result| result.is_error == Some(true))
    );
    assert!(text(&results(&events)[2]).contains("less than or equal to 300000"));
    let tool = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ModelCall(call) => call
                .request
                .tools
                .as_ref()?
                .iter()
                .find(|tool| tool.name == "wait"),
            _ => None,
        })
        .unwrap();
    let timeout = &tool.input_schema.properties.as_ref().unwrap()["timeoutMs"];
    assert_eq!(timeout.schema_type, Some(SchemaType::Integer));
    assert_eq!(timeout.extensions["minimum"], 1);
    assert_eq!(timeout.extensions["maximum"], 300000);
    assert_eq!(timeout.extensions["default"], 300000);
    session.idle("main").await.unwrap();
    harness
        .run(&session, &[("wait", json!({"timeoutMs":1}))])
        .await;
    let events = until(&session, "minimum timeout", |events| {
        results(events).len() == 4
    })
    .await;
    assert_eq!(text(&results(&events)[3]), "wait ended: timeout");
    session.idle("main").await.unwrap();
    harness
        .run(&session, &[("wait", json!({"timeoutMs":300000}))])
        .await;
    until(&session, "maximum wait started", |events| {
        count(events, "step/tool-call") == 3
    })
    .await;
    session
        .submit("continue now".into(), InputMode::Steer, "main")
        .await
        .unwrap();
    let events = until(&session, "maximum wait steered", |events| {
        results(events).len() == 5
    })
    .await;
    assert_eq!(text(&results(&events)[4]), "wait ended: steer");
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_ends_on_the_matching_completion_not_on_the_input_that_started_the_turn() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let first = harness.cwd.join("first-ready");
    harness.model.push(&[(
        "exec",
        json!({"command": format!("while [ ! -f '{}' ]; do sleep 0.01; done; echo one", first.display()), "runInBackground": true}),
    )]);
    harness
        .run(
            &session,
            &[("wait", json!({"taskId": "$TASK", "timeoutMs": 20000}))],
        )
        .await;
    until(&session, "matching wait started", |events| {
        count(events, "step/tool-call") == 2
    })
    .await;
    std::fs::write(first, "").unwrap();
    let events = until(&session, "wait", |events| wait_texts(events).len() == 1).await;
    let task = task_of(&results(&events)[0]);
    assert_eq!(
        wait_texts(&events),
        vec![format!("wait ended: notification ({task})")]
    );
    session.idle("main").await.unwrap();

    let second = harness.cwd.join("second-ready");
    harness.model.push(&[(
        "exec",
        json!({"command": format!("while [ ! -f '{}' ]; do sleep 0.01; done; echo two", second.display()), "runInBackground": true}),
    )]);
    harness
        .run(
            &session,
            &[("wait", json!({"taskId": "exec-other", "timeoutMs": 1500}))],
        )
        .await;
    until(&session, "nonmatching wait started", |events| {
        count(events, "step/tool-call") == 4
    })
    .await;
    std::fs::write(second, "").unwrap();
    let events = until(&session, "timeout", |events| wait_texts(events).len() == 2).await;
    assert_eq!(wait_texts(&events)[1], "wait ended: timeout");
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_ends_on_a_steer_or_a_stop_and_refuses_a_second_wait() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let mut waiter = wait::subscribe(
        &session
            .line("main")
            .and_then(|owner| owner.service::<wait::Wait>())
            .unwrap(),
    );
    harness
        .run(&session, &[("wait", json!({"timeoutMs": 20000}))])
        .await;
    until(&session, "tool call", |events| {
        count(events, "step/tool-call") == 1
    })
    .await;
    tokio::time::timeout(FLOW_GUARD, waiter.subscribed())
        .await
        .unwrap_or_else(|_| panic!("the wait tool never registered its subscription"));
    session
        .submit("steer".into(), InputMode::Steer, "main")
        .await
        .unwrap();
    let events = until(&session, "steer", |events| wait_texts(events).len() == 1).await;
    assert_eq!(wait_texts(&events)[0], "wait ended: steer");
    session.idle("main").await.unwrap();

    let mut waiter = wait::subscribe(
        &session
            .line("main")
            .and_then(|owner| owner.service::<wait::Wait>())
            .unwrap(),
    );
    harness
        .run(
            &session,
            &[
                ("wait", json!({"timeoutMs": 20000})),
                ("wait", json!({"timeoutMs": 20000})),
            ],
        )
        .await;
    until(&session, "second batch", |events| {
        count(events, "step/tool-call") == 2
    })
    .await;
    tokio::time::timeout(FLOW_GUARD, waiter.subscribed())
        .await
        .unwrap_or_else(|_| panic!("the wait tool never registered its second subscription"));
    session.stop("main", "user stop".into()).await.unwrap();
    let events = until(&session, "stop", |events| wait_texts(events).len() == 3).await;
    let mut texts = wait_texts(&events)[1..].to_vec();
    texts.sort();
    assert_eq!(
        texts,
        vec![
            "wait ended: interrupted".to_owned(),
            "wait is already running in this session.".to_owned()
        ]
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steer_the_model_read_does_not_end_a_later_wait() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let ready = harness.cwd.join("steer-read-ready");
    harness
        .model
        .push(&[("exec", json!({"command": "sleep 1; echo one"}))]);
    harness.model.push(&[(
        "exec",
        json!({"command": format!("while [ ! -f '{}' ]; do sleep 0.01; done; echo two", ready.display()), "runInBackground": true}),
    )]);
    harness
        .run(&session, &[("wait", json!({"timeoutMs": 20000}))])
        .await;
    until(&session, "the foreground command", |events| {
        count(events, "step/tool-call") == 1
    })
    .await;
    session
        .submit("clean up instead".into(), InputMode::Steer, "main")
        .await
        .unwrap();
    let events = until(&session, "the background task and the wait", |events| {
        count(events, "step/tool-call") == 3
    })
    .await;
    assert_eq!(
        count(&events, "input/consumed"),
        2,
        "the model read the steer before it waited: {:#?}",
        events
            .iter()
            .map(|event| event.kind.key())
            .collect::<Vec<_>>()
    );
    std::fs::write(ready, "").unwrap();
    let events = until(&session, "the wait", |events| wait_texts(events).len() == 1).await;
    let task = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some(data.task_id.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        wait_texts(&events),
        vec![format!("wait ended: notification ({task})")]
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_background_notice_the_model_read_does_not_end_a_later_wait() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let first = harness.cwd.join("notice-read-first");
    let second = harness.cwd.join("notice-read-second");
    harness.model.push(&[(
        "exec",
        json!({"command": format!("while [ ! -f '{}' ]; do sleep 0.01; done; echo one", first.display()), "runInBackground": true}),
    )]);
    harness
        .model
        .push(&[("exec", json!({"command": "sleep 1; echo two"}))]);
    harness.model.push(&[(
        "exec",
        json!({"command": format!("while [ ! -f '{}' ]; do sleep 0.01; done; echo three", second.display()), "runInBackground": true}),
    )]);
    harness
        .run(&session, &[("wait", json!({"timeoutMs": 20000}))])
        .await;
    until(&session, "the running command", |events| {
        count(events, "step/tool-call") == 2
    })
    .await;
    std::fs::write(first, "").unwrap();
    let events = until(&session, "the second task and the wait", |events| {
        count(events, "step/tool-call") == 4
    })
    .await;
    assert_eq!(
        count(&events, "input/consumed"),
        2,
        "the model read the first notice before it waited: {:#?}",
        events
            .iter()
            .map(|event| event.kind.key())
            .collect::<Vec<_>>()
    );
    std::fs::write(second, "").unwrap();
    let events = until(&session, "the wait", |events| wait_texts(events).len() == 1).await;
    let task = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some(data.task_id.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        wait_texts(&events),
        vec![format!("wait ended: notification ({task})")]
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_reports_a_task_whose_notice_the_model_already_read() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let ready = harness.cwd.join("notice-read-task");
    harness.model.push(&[(
        "exec",
        json!({"command": format!("while [ ! -f '{}' ]; do sleep 0.01; done; echo one", ready.display()), "runInBackground": true}),
    )]);
    harness
        .model
        .push(&[("wait", json!({"taskId": "$TASK", "timeoutMs": 20000}))]);
    harness
        .run(
            &session,
            &[("wait", json!({"taskId": "$TASK", "timeoutMs": 1500}))],
        )
        .await;
    until(&session, "the first wait", |events| {
        count(events, "step/tool-call") == 2
    })
    .await;
    std::fs::write(ready, "").unwrap();
    let events = until(&session, "the second wait", |events| {
        wait_texts(events).len() == 2
    })
    .await;
    let task = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some(data.task_id.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        wait_texts(&events),
        vec![
            format!("wait ended: notification ({task})"),
            format!("wait ended: notification ({task}) was already delivered above.")
        ]
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_reload_settles_the_tool_call_without_a_user_stop() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let old = session
        .line("main")
        .and_then(|owner| owner.service::<wait::Wait>())
        .unwrap();
    let mut waiter = wait::subscribe(&old);
    harness
        .run(&session, &[("wait", json!({"timeoutMs": 60000}))])
        .await;
    until(&session, "wait call dispatched", |events| {
        count(events, "step/tool-call") == 1
    })
    .await;
    tokio::time::timeout(FLOW_GUARD, waiter.subscribed())
        .await
        .unwrap_or_else(|_| panic!("the wait tool never registered before the reload"));
    assert_eq!(
        old.wait(wait::WaitCallRequest {
            task_id: None,
            timeout_ms: 0,
        })
        .await,
        Err(wait::WaitCallError::AlreadyWaiting),
        "the real model call must be waiting before reload"
    );
    let id = session
        .branch_diagnostics("main")
        .unwrap()
        .plugins
        .iter()
        .find(|part| part.name == "WaitBranch")
        .unwrap()
        .id;
    tokio::time::timeout(
        FLOW_GUARD,
        harness.seen.ctx("main").view(id).unwrap().restart(),
    )
    .await
    .expect("reload drains the accepted wait without a user stop")
    .unwrap();
    let events = until(&session, "reload settles the turn", |events| {
        count(events, "turn/end") == 1
    })
    .await;
    let result = &results(&events)[0];
    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        result.structured_content.as_ref().unwrap()["settlement"],
        CAPABILITY_RELOADING
    );
    assert!(text(result).contains(CAPABILITY_RELOADING));
    assert!(events.iter().any(|event| matches!(&event.kind,
        EventKind::TurnEnd(data) if matches!(data.outcome, TurnOutcome::Failed { .. }))));
    assert_eq!(
        count(&events, "model/call"),
        1,
        "the failed turn must not advance the model"
    );
    assert_eq!(
        count(&events, "stop/interrupt"),
        0,
        "no caller stop supplies the cancellation"
    );
    assert_eq!(
        old.wait(wait::WaitCallRequest {
            task_id: None,
            timeout_ms: 0,
        })
        .await,
        Err(wait::WaitCallError::Reloading)
    );
    session.idle("main").await.unwrap();
    harness
        .run(&session, &[("wait", json!({"timeoutMs": 1}))])
        .await;
    let events = until(&session, "new generation accepts wait", |events| {
        count(events, "turn/end") == 2
    })
    .await;
    assert_eq!(text(&results(&events)[1]), "wait ended: timeout");
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test]
async fn wait_service_reload_ends_native_and_face_calls_and_refuses_old_handles() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let ctx = harness.seen.ctx("main");
    let old = session
        .line("main")
        .and_then(|owner| owner.service::<wait::Wait>())
        .unwrap();
    let mut call = Box::pin(old.wait(wait::WaitCallRequest {
        task_id: None,
        timeout_ms: 60000,
    }));
    assert!(futures_util::poll!(call.as_mut()).is_pending());
    let id = session
        .branch_diagnostics("main")
        .unwrap()
        .plugins
        .iter()
        .find(|part| part.name == "WaitBranch")
        .unwrap()
        .id;
    let (result, reload) = tokio::time::timeout(FLOW_GUARD, async {
        tokio::join!(call, ctx.view(id).unwrap().restart())
    })
    .await
    .expect("native call and reload both finish");
    assert_eq!(result, Err(wait::WaitCallError::Reloading));
    reload.unwrap();
    assert_eq!(
        old.wait(wait::WaitCallRequest {
            task_id: None,
            timeout_ms: 0,
        })
        .await,
        Err(wait::WaitCallError::Reloading)
    );

    let current = session
        .line("main")
        .and_then(|owner| owner.service::<wait::Wait>())
        .unwrap();
    let mut dropped = Box::pin(current.wait(wait::WaitCallRequest {
        task_id: None,
        timeout_ms: 60000,
    }));
    assert!(futures_util::poll!(dropped.as_mut()).is_pending());
    drop(dropped);

    let instance = group_instance(&session.branch_diagnostics("main").unwrap(), "BranchScope");
    let face = ctx
        .get_at::<dyn HostDispatch>(&host_key("wait").instance(instance))
        .unwrap();
    let mut waiter = wait::subscribe(&current);
    let arguments = || vec![json!({"timeoutMs": 60000}).into()];
    let mut call = Box::pin(settle(
        face.invoke("wait", BridgeValue::List(arguments())).unwrap(),
    ));
    tokio::time::timeout(FLOW_GUARD, async {
        tokio::select! {
            result = &mut call => panic!("wait ended before replacement: {result:?}"),
            _ = waiter.subscribed() => {},
        }
    })
    .await
    .expect("the face wait has claimed the single-wait slot");
    let duplicate = settle(face.invoke("wait", BridgeValue::List(arguments())).unwrap())
        .await
        .expect_err("the face preserves the occupied-slot error");
    assert_eq!(duplicate.code(), Some("AlreadyWaiting"));

    let id = session
        .branch_diagnostics("main")
        .unwrap()
        .plugins
        .iter()
        .find(|part| part.name == "WaitBranch")
        .unwrap()
        .id;
    let (result, reload) = tokio::time::timeout(FLOW_GUARD, async {
        tokio::join!(call, ctx.view(id).unwrap().restart())
    })
    .await
    .expect("face call and reload both finish");
    let error = result.expect_err("face reports generation termination");
    assert_eq!(error.code(), Some("Reloading"));
    assert!(error.to_string().contains(CAPABILITY_RELOADING));
    reload.unwrap();
    let error = face
        .invoke("wait", BridgeValue::List(arguments()))
        .expect_err("retired face cannot resolve its service generation");
    assert_eq!(error.code(), Some("unavailable"));
    let current = session
        .line("main")
        .and_then(|owner| owner.service::<wait::Wait>())
        .unwrap();
    assert!(matches!(
        current
            .wait(wait::WaitCallRequest {
                task_id: None,
                timeout_ms: 0,
            })
            .await,
        Ok(wait::WaitResult::Timeout { .. })
    ));
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bridge_call_interruption_releases_wait_slot_while_caller_row_stays_alive() {
    use rutis_bridge::session::{Connection, Dispatch, Endpoint, Reply, host_key_in};
    use rutis_bridge::{LocalId, PeerId, Session as BridgeSession};
    use std::collections::HashMap;

    struct RemoteRuntime {
        targets: Mutex<HashMap<String, String>>,
    }
    impl Dispatch for RemoteRuntime {
        fn invoke(&self, _: &Connection, _: &str, method: &str, args: BridgeValue) -> Reply {
            match method {
                "mount" => Ok(BridgeValue::Data(json!({
                    "services": {},
                    "features": ["rows.v2", "hosts", "leaf"],
                    "plugins": null,
                }))),
                "rows.schema" => Ok(BridgeValue::Data(json!({
                    "inject": ["wait", "sessionScope"],
                    "optional": [],
                    "provides": {},
                }))),
                "hosts.provide" => {
                    let list = args.json()?;
                    let name = list[0].as_str().unwrap_or_default();
                    if let Some(label) = list.get(2).and_then(|value| value.as_str()) {
                        self.targets
                            .lock()
                            .unwrap()
                            .insert(name.to_owned(), format!("host:{name}\0{label}"));
                    }
                    Ok(BridgeValue::Undefined)
                }
                _ => Ok(BridgeValue::Undefined),
            }
        }
    }

    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    let wait = session
        .line("main")
        .and_then(|owner| owner.service::<wait::Wait>())
        .unwrap();
    let branch_ctx = harness.seen.ctx("main");
    let branch_instance =
        group_instance(&session.branch_diagnostics("main").unwrap(), "BranchScope");
    let session_instance = group_instance(&session.diagnostics().unwrap(), "SessionScope");

    let row = branch_ctx.clone();
    if row.get::<LocalId>().is_none() {
        row.provide(LocalId(PeerId::new("dim-host").unwrap()))
            .unwrap();
    }
    let wait_dispatch = branch_ctx
        .get_at::<dyn HostDispatch>(&host_key_in("wait", branch_instance))
        .expect("wait exports a generated HostDispatch");
    if row.get_at(&host_key("wait")).is_none() {
        row.provide_at::<dyn HostDispatch>(host_key("wait"), wait_dispatch)
            .unwrap();
    }
    let scope_dispatch = branch_ctx
        .get_at::<dyn HostDispatch>(&host_key_in("sessionScope", session_instance))
        .expect("sessionScope exports a generated HostDispatch");
    if row.get_at(&host_key("sessionScope")).is_none() {
        row.provide_at::<dyn HostDispatch>(host_key("sessionScope"), scope_dispatch)
            .unwrap();
    }

    let (host_channel, remote_channel) = rutis_bridge::memory::pair();
    let remote_runtime = Arc::new(RemoteRuntime {
        targets: Mutex::new(HashMap::new()),
    });
    let mut remote_endpoint = Endpoint::rust(PeerId::new("remote-wait-runtime").unwrap());
    remote_endpoint.capabilities.push("runtime".into());
    let remote_conn =
        Connection::open(remote_channel, remote_runtime.clone(), remote_endpoint).unwrap();

    let (greeted, remote_ready) = tokio::join!(
        BridgeSession::handshake(&row, host_channel),
        remote_conn.ready()
    );
    remote_ready.unwrap();
    let greeted = greeted.unwrap();
    let bridge_handle = greeted.handle();
    let bridge_fiber = row.plugin(greeted);
    (&bridge_fiber).await.unwrap();

    let remote_row = bridge_handle.run("waiter", json!({})).unwrap();
    remote_row.loaded().await.unwrap();
    let wait_target = remote_runtime
        .targets
        .lock()
        .unwrap()
        .get("wait")
        .cloned()
        .expect("bridge leased wait for the remote row");
    let scope_target = remote_runtime
        .targets
        .lock()
        .unwrap()
        .get("sessionScope")
        .cloned()
        .expect("bridge leased sessionScope for the remote row");

    let mut subscribed = wait::subscribe(&wait);
    let long_ref = remote_conn
        .invoke_async(
            &wait_target,
            "wait",
            BridgeValue::List(vec![json!({"timeoutMs": 60000}).into()]),
        )
        .await
        .unwrap();
    let awaiting = tokio::spawn(settle(long_ref));
    tokio::time::timeout(FLOW_GUARD, subscribed.subscribed())
        .await
        .expect("direct bridge wait claims the slot");
    let duplicate = settle(
        remote_conn
            .invoke_async(
                &wait_target,
                "wait",
                BridgeValue::List(vec![json!({"timeoutMs": 1}).into()]),
            )
            .await
            .unwrap(),
    )
    .await
    .expect_err("second direct wait fails while first holds the slot");
    assert_eq!(duplicate.code(), Some("AlreadyWaiting"), "{duplicate:?}");

    awaiting.abort();
    let _ = awaiting.await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reply = settle(
            remote_conn
                .invoke_async(
                    &wait_target,
                    "wait",
                    BridgeValue::List(vec![json!({"timeoutMs": 1}).into()]),
                )
                .await
                .unwrap(),
        )
        .await;
        match reply {
            Ok(value) => {
                let value = decode_value::<Value>(value).unwrap();
                assert_eq!(value["reason"], "timeout", "{value}");
                break;
            }
            Err(error)
                if error.code() == Some("AlreadyWaiting")
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => {
                panic!("direct bridge interruption must release the wait slot: {error:?}")
            }
        }
    }

    let mut subscribed = wait::subscribe(&wait);
    let routed_long = remote_conn
        .invoke_async(
            &scope_target,
            "lineCall",
            BridgeValue::List(vec![
                json!({
                    "lineId": "main",
                    "service": "wait",
                    "method": "wait",
                    "args": [{"timeoutMs": 60000}],
                })
                .into(),
            ]),
        )
        .await
        .unwrap();
    let routed_awaiting = tokio::spawn(settle(routed_long));
    tokio::time::timeout(FLOW_GUARD, subscribed.subscribed())
        .await
        .expect("routed bridge wait claims the slot");
    let routed_duplicate = settle(
        remote_conn
            .invoke_async(
                &scope_target,
                "lineCall",
                BridgeValue::List(vec![
                    json!({
                        "lineId": "main",
                        "service": "wait",
                        "method": "wait",
                        "args": [{"timeoutMs": 1}],
                    })
                    .into(),
                ]),
            )
            .await
            .unwrap(),
    )
    .await
    .expect_err("second routed wait fails while first holds the slot");
    assert_eq!(
        routed_duplicate.code(),
        Some("owner"),
        "{routed_duplicate:?}"
    );
    let data = routed_duplicate
        .data()
        .expect("routed Owner failure carries structured data");
    assert_eq!(data["owner"]["code"], "AlreadyWaiting", "{data}");

    routed_awaiting.abort();
    let _ = routed_awaiting.await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reply = settle(
            remote_conn
                .invoke_async(
                    &scope_target,
                    "lineCall",
                    BridgeValue::List(vec![
                        json!({
                            "lineId": "main",
                            "service": "wait",
                            "method": "wait",
                            "args": [{"timeoutMs": 1}],
                        })
                        .into(),
                    ]),
                )
                .await
                .unwrap(),
        )
        .await;
        match reply {
            Ok(value) => {
                let value = decode_value::<Value>(value).unwrap();
                assert_eq!(value["reason"], "timeout", "{value}");
                break;
            }
            Err(error)
                if error
                    .data()
                    .is_some_and(|data| data["owner"]["code"] == "AlreadyWaiting")
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => {
                panic!("routed bridge interruption must release the wait slot: {error:?}")
            }
        }
    }

    drop(remote_row);
    drop(remote_conn);
    session.close().await.unwrap();
    harness.shutdown().await;
}

fn group_instance(diagnostics: &RuntimeDiagnostics, scope: &str) -> InstanceId {
    let scope = diagnostics
        .plugins
        .iter()
        .find(|plugin| plugin.name == scope)
        .unwrap_or_else(|| panic!("no {scope} part"));
    let group = scope.parent.expect("a scope part runs in a group");
    diagnostics
        .plugins
        .iter()
        .find(|plugin| plugin.id == group)
        .expect("the scope group")
        .instance
}

async fn face_call(
    ctx: &Ctx,
    instance: InstanceId,
    name: &str,
    method: &str,
    args: Vec<BridgeValue>,
) -> Value {
    let dispatch = ctx
        .get_at::<dyn HostDispatch>(&host_key(name).instance(instance))
        .unwrap_or_else(|| panic!("{name} is not a face in this instance"));
    let reply = dispatch
        .invoke(method, BridgeValue::List(args))
        .unwrap_or_else(|error| panic!("{name}.{method}: {error}"));
    decode_value(settle(reply).await.expect("a successful call")).expect("a data reply")
}

async fn face_error(
    ctx: &Ctx,
    instance: InstanceId,
    name: &str,
    method: &str,
    args: Vec<BridgeValue>,
) -> rutis_bridge::session::Error {
    let dispatch = ctx
        .get_at::<dyn HostDispatch>(&host_key(name).instance(instance))
        .unwrap_or_else(|| panic!("{name} is not a face in this instance"));
    let reply = dispatch
        .invoke(method, BridgeValue::List(args))
        .unwrap_or_else(|error| panic!("{name}.{method}: {error}"));
    settle(reply).await.expect_err("the call fails")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn background_exec_face_answers_as_the_typed_service() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "exec",
                json!({"command": "printf 'face-output'; sleep 30", "runInBackground": true}),
            )],
        )
        .await;
    let events = until(&session, "start", |events| count(events, "turn/end") == 1).await;
    let task = task_of(&results(&events)[0]);
    session.idle("main").await.unwrap();

    let background = session
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                background.output(task.clone()).await.as_deref(),
                Ok("face-output")
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let ctx = harness.seen.ctx("main");
    let instance = group_instance(&session.branch_diagnostics("main").unwrap(), "BranchScope");

    let typed = background.output(task.clone()).await.unwrap();
    let wire = face_call(
        &ctx,
        instance,
        "backgroundExec",
        "output",
        vec![json!(task).into()],
    )
    .await;
    assert_eq!(
        wire,
        json!(typed),
        "the face reads the tail the owner reads"
    );

    let typed = background.output_page(task.clone(), 0, 64).await.unwrap();
    let wire = face_call(
        &ctx,
        instance,
        "backgroundExec",
        "outputPage",
        vec![json!(task).into(), json!(0).into(), json!(64).into()],
    )
    .await;
    assert_eq!(serde_json::to_value(&typed).unwrap(), wire);

    assert!(matches!(
        background.output_page(task.clone(), 0, 0).await,
        Err(OutputPageError::InvalidLimit)
    ));
    let error = face_error(
        &ctx,
        instance,
        "backgroundExec",
        "outputPage",
        vec![json!(task).into(), json!(0).into(), json!(0).into()],
    )
    .await;
    assert_eq!(error.code(), Some("invalidLimit"));

    assert!(matches!(
        background.wait(task.clone(), 0).await,
        Err(workspace_tools::background::WaitError::Timeout)
    ));
    let error = face_error(
        &ctx,
        instance,
        "backgroundExec",
        "wait",
        vec![json!(task).into(), json!(0).into()],
    )
    .await;
    assert_eq!(error.code(), Some("timeout"));

    let watches = workspace_tools::background::testing::completion_watches(&background, &task);
    let dispatch = ctx
        .get_at::<dyn HostDispatch>(&host_key("backgroundExec").instance(instance))
        .unwrap();
    let reply = dispatch
        .invoke(
            "wait",
            BridgeValue::List(vec![json!(task).into(), json!(60_000).into()]),
        )
        .unwrap();
    let mut waiting = Box::pin(settle(reply));
    assert!(futures_util::poll!(waiting.as_mut()).is_pending());
    tokio::time::timeout(FLOW_GUARD, async {
        while workspace_tools::background::testing::completion_watches(&background, &task)
            != watches + 1
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the admitted face call owns a completion watch");
    drop(waiting);
    tokio::time::timeout(FLOW_GUARD, async {
        while workspace_tools::background::testing::completion_watches(&background, &task)
            != watches
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("abandoning the face call releases its completion watch");
    assert_eq!(
        background.output(task.clone()).await.unwrap(),
        "face-output"
    );

    let wire = face_call(
        &ctx,
        instance,
        "backgroundExec",
        "stop",
        vec![json!(task).into()],
    )
    .await;
    let typed = background.stop(task.clone()).await.unwrap();
    assert_eq!(wire, serde_json::to_value(&typed).unwrap());
    assert_eq!(typed.status, ExecStatus::Cancelled);

    let typed = background.output_page(task.clone(), 0, 64).await.unwrap();
    assert_eq!(typed.text, "face-output");
    let wire = face_call(
        &ctx,
        instance,
        "backgroundExec",
        "outputPage",
        vec![json!(task).into(), json!(0).into(), json!(64).into()],
    )
    .await;
    assert_eq!(serde_json::to_value(&typed).unwrap(), wire);

    let typed = background.wait(task.clone(), 0).await.unwrap();
    let wire = face_call(
        &ctx,
        instance,
        "backgroundExec",
        "wait",
        vec![json!(task).into(), json!(0).into()],
    )
    .await;
    assert_eq!(wire, serde_json::to_value(&typed).unwrap());

    assert!(matches!(
        background.output_page("no-such-task".into(), 0, 64).await,
        Err(OutputPageError::Unknown)
    ));
    let error = face_error(
        &ctx,
        instance,
        "backgroundExec",
        "outputPage",
        vec![
            json!("no-such-task").into(),
            json!(0).into(),
            json!(64).into(),
        ],
    )
    .await;
    assert_eq!(error.code(), Some("unknown"));

    let id = session.id().to_owned();
    session.close().await.unwrap();
    let restored = harness
        .agent
        .restore_session(id, Default::default())
        .await
        .unwrap();
    restored.idle("main").await.unwrap();
    let background = restored
        .line("main")
        .and_then(|owner| owner.service::<BackgroundExec>())
        .unwrap();
    let ctx = harness.seen.ctx("main");
    let instance = group_instance(&restored.branch_diagnostics("main").unwrap(), "BranchScope");
    let terminal = serde_json::to_value(&typed).unwrap();
    assert_eq!(
        serde_json::to_value(background.wait(task.clone(), 0).await.unwrap()).unwrap(),
        terminal
    );
    assert_eq!(
        serde_json::to_value(background.stop(task.clone()).await.unwrap()).unwrap(),
        terminal
    );
    assert_eq!(
        background
            .output_page(task.clone(), 0, 64)
            .await
            .unwrap()
            .text,
        "face-output"
    );

    for (method, args, expected) in [
        (
            "wait",
            vec![json!(task).into(), json!(0).into()],
            terminal.clone(),
        ),
        ("stop", vec![json!(task).into()], terminal),
        (
            "outputPage",
            vec![json!(task).into(), json!(0).into(), json!(64).into()],
            serde_json::to_value(background.output_page(task.clone(), 0, 64).await.unwrap())
                .unwrap(),
        ),
    ] {
        assert_eq!(
            face_call(&ctx, instance, "backgroundExec", method, args.clone()).await,
            expected
        );
        harness
            .store
            .hold_next_query()
            .send(Err(AgentError::Storage("task history unavailable".into())))
            .unwrap();
        let error = face_error(&ctx, instance, "backgroundExec", method, args.clone()).await;
        harness.store.entered.notified().await;
        assert_eq!(error.code(), Some("read"), "{method}: {error}");
        assert!(
            error.to_string().contains("task history unavailable"),
            "{error}"
        );

        let mut release = harness.store.hold_next_query();
        let dispatch = ctx
            .get_at::<dyn HostDispatch>(&host_key("backgroundExec").instance(instance))
            .unwrap();
        let mut reading = Box::pin(settle(
            dispatch
                .invoke(method, BridgeValue::List(args.clone()))
                .unwrap(),
        ));
        tokio::select! {
            result = &mut reading => panic!("{method} completed before the held query: {result:?}"),
            _ = harness.store.entered.notified() => {},
        }
        drop(reading);
        tokio::time::timeout(FLOW_GUARD, release.closed())
            .await
            .expect("abandoning the face releases the historical query");
        assert_eq!(
            face_call(&ctx, instance, "backgroundExec", method, args).await,
            expected
        );
    }
    assert!(matches!(
        background.wait("no-such-task".into(), 0).await,
        Err(workspace_tools::background::WaitError::Unknown)
    ));
    assert!(matches!(
        background.stop("no-such-task".into()).await,
        Err(workspace_tools::background::TaskError::Unknown)
    ));
    restored.close().await.unwrap();
    harness.shutdown().await;
}

fn tool_texts(events: &[Arc<AgentEvent>]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data.results.clone()),
            _ => None,
        })
        .flat_map(|results| results.into_iter())
        .map(|result| match result.result.content {
            ToolContent::Text(text) => text,
            other => format!("{other:?}"),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_that_edits_then_reads_sees_the_edit() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let mut config = harness.config();
    config.tools = Some(vec![
        "read".into(),
        "write".into(),
        "edit".into(),
        "exec".into(),
    ]);
    let session = harness
        .agent
        .create_session(config, Default::default())
        .await
        .unwrap();
    let path = harness.cwd.join("batch-read.txt");
    std::fs::write(&path, "before\n").unwrap();
    let target = path.to_string_lossy().into_owned();
    harness
        .run(
            &session,
            &[
                ("read", json!({"path": target})),
                (
                    "edit",
                    json!({"path": target, "oldText": "before", "newText": "after"}),
                ),
                ("read", json!({"path": target})),
            ],
        )
        .await;
    let events = until(&session, "the whole batch", |events| {
        tool_texts(events).len() == 3
    })
    .await;
    let results = tool_texts(&events);
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(results[0].contains("before"), "{results:?}");
    assert!(results[1].contains("Edited"), "{results:?}");
    assert!(
        results[2].contains("after"),
        "the second read sees the edit: {results:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_that_edits_then_runs_a_command_sees_the_edit() {
    let harness = Harness::new(platform(&[]).await, Hook::None).await;
    let mut config = harness.config();
    config.tools = Some(vec!["read".into(), "edit".into(), "exec".into()]);
    let session = harness
        .agent
        .create_session(config, Default::default())
        .await
        .unwrap();
    let path = harness.cwd.join("batch-exec.txt");
    std::fs::write(&path, "before\n").unwrap();
    let target = path.to_string_lossy().into_owned();
    harness
        .run(
            &session,
            &[
                ("read", json!({"path": target})),
                (
                    "edit",
                    json!({"path": target, "oldText": "before", "newText": "after"}),
                ),
                (
                    "exec",
                    json!({"command": format!("cat {target}"), "title": "cat"}),
                ),
            ],
        )
        .await;
    let events = until(&session, "the whole batch", |events| {
        tool_texts(events).len() == 3
    })
    .await;
    let results = tool_texts(&events);
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(
        results[2].contains("after"),
        "the command sees the edit: {results:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_recovery_wake_faults_the_session_and_is_posted_once_on_retry() {
    for failure in [1, 2] {
        tokio::time::timeout(FLOW_GUARD, async {
            let harness = Harness::new(platform(&[]).await, Hook::None).await;
            let session = harness.session().await;
            let id = session.id().to_owned();
            unload_once_released(&session).await;
            let ids = stored(
                &harness,
                &id,
                vec![
                    EventKind::ExecStarted(ExecStartedData {
                        turn_id: "old-turn".into(),
                        request_id: "old-request".into(),
                        call_id: "old-call".into(),
                        task_id: "owed-task".into(),
                        description: "owed task".into(),
                        title: None,
                        output_path: harness
                            .output_root
                            .join("owed.log")
                            .to_string_lossy()
                            .into_owned(),
                        env: None,
                    }),
                    EventKind::ExecEnded(ExecEndedData {
                        task_id: "owed-task".into(),
                        status: ExecStatus::Completed,
                        result: ToolResult::text("already finished"),
                    }),
                ],
            )
            .await;
            harness
                .store
                .fail_next_wake
                .store(failure, Ordering::SeqCst);
            match harness
                .agent
                .restore_session(id.clone(), Default::default())
                .await
            {
                Err(error) => assert!(
                    error.to_string().contains("injected exec wake failure"),
                    "{error}"
                ),
                Ok(failed) => {
                    let error = failed.idle("main").await.unwrap_err();
                    assert!(
                        error.to_string().contains("injected exec wake failure"),
                        "{error}"
                    );
                    if let Err(error) = failed.close().await {
                        assert!(
                            error.to_string().contains("injected exec wake failure"),
                            "{error}"
                        );
                    }
                }
            }
            assert!(
                harness.store.fail_next_wake.load(Ordering::SeqCst) == 0,
                "the recovery attempted the owed wake"
            );
            let key = TimelineKey {
                session_id: id.clone(),
                branch_id: "main".into(),
            };
            let head = harness.store.head(&key).await.unwrap();
            let persisted =
                dim_agent_runtime::testing::store_events(harness.store.as_ref(), &key, 1..=head)
                    .await
                    .unwrap();
            assert!(
                notifications(&persisted).is_empty(),
                "failed wake was not committed"
            );
            assert_eq!(ended(&persisted).len(), 1);
            let recovered = harness
                .agent
                .restore_session(id.clone(), Default::default())
                .await
                .unwrap();
            recovered.idle("main").await.unwrap();
            let events = local_events(&recovered).await;
            assert_eq!(
                notifications(&events),
                vec![("owed-task".into(), ids[1].clone())]
            );
            assert_eq!(
                ended(&events).len(),
                1,
                "recovery must not rerun or re-end the process"
            );
            unload_once_released(&recovered).await;
            let repeated = harness
                .agent
                .restore_session(id, Default::default())
                .await
                .unwrap();
            repeated.idle("main").await.unwrap();
            assert_eq!(
                notifications(&local_events(&repeated).await),
                vec![("owed-task".into(), ids[1].clone())]
            );
            harness.shutdown().await;
        })
        .await
        .expect("failed wake recovery completes without losing its obligation");
    }
}
