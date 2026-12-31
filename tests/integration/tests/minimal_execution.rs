use crate::compaction_support;
use crate::process_support;
use dim_agent_capabilities::host_platform::toolchain::Toolchains;
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_capabilities::{
    defaults::adapters::DefaultPrepareModelPlugin,
    file_storage::FileStoragePlugin,
    history::HistoryRenderer,
    host::*,
    host_platform::execution_settings::{ExecutionSettings, Switches},
    host_platform::{
        ExecShellRuntime, HostFacts, HostPlatform, HostPlatformConfig, HostPlatformPlugin,
        OutputEncoding, ShellEdition, ShellSource, ShellStatus, resolve_shell, testing,
    },
    model_provider::ModelProviderPlugin,
    permission::PermissionRules,
    shell::session::{CallContext, ShellCommandRequest, ShellSession},
    skills::SkillsCatalogPlugin,
};
use dim_agent_runtime::testing::MinimalHost;
use dim_agent_runtime::testing::{branch_events, chain_events};
use dim_agent_runtime::*;
use dim_agent_types::*;
use process_support::{alive, gone, pid_in};
use rutis::host::CtxHost;
use rutis::{Ctx, Plugin};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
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
impl ModelDriver for Script {
    fn invoke(
        &self,
        _request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let id = format!("m{}", self.count.fetch_add(1, Ordering::Relaxed));
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: id.clone(),
            })];
            let reason = match self.replies.lock().unwrap().pop_front() {
                Some(calls) => {
                    for (index, (name, input)) in calls.into_iter().enumerate() {
                        let Value::Object(input) = input else {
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

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "dim-minimal-exec-{}-{}-{name}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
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

struct Harness {
    agent: MinimalHost,
    model: Arc<Script>,
    store: Arc<MemoryTimelineStore>,
    cwd: PathBuf,
    owned_dirs: Vec<PathBuf>,
    compacting: bool,
}

impl Harness {
    async fn new(facts: HostFacts) -> Self {
        Self::with_context(facts, false).await
    }
    async fn new_compacting(facts: HostFacts) -> Self {
        Self::with_context(facts, true).await
    }
    async fn with_context(mut facts: HostFacts, compacting: bool) -> Self {
        let home = scratch("home");
        facts.home = home.clone();
        let cwd = scratch("cwd");
        facts.env.retain(|(name, _)| name != "HOME");
        facts.env.push(("HOME".into(), cwd.as_os_str().into()));
        let mut harness = Self::with_platform_context(
            test_platform(testing::platform_with(facts)),
            cwd,
            compacting,
        )
        .await;
        harness.owned_dirs.push(home);
        harness
    }
    async fn with_platform(platform: impl FnOnce(&mut AgentBuilder), cwd: PathBuf) -> Self {
        Self::with_platform_context(platform, cwd, false).await
    }
    async fn with_platform_context(
        platform: impl FnOnce(&mut AgentBuilder),
        cwd: PathBuf,
        compacting: bool,
    ) -> Self {
        let model = Arc::new(Script::default());
        let store = Arc::new(MemoryTimelineStore::default());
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
            .session_value(Arc::new(PermissionRules::empty()))
            .session_value(Arc::new(CompactionStrategyHost(compacting.then(|| {
                Arc::new(compaction_support::Window::default()) as Arc<dyn CompactionStrategy>
            }))))
            .require_feature(
                Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                    Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
                }),
            );
        dim_agent_capabilities::defaults::install_minimal_execution(
            &mut builder,
            ModelProviderPlugin::new,
        );
        builder.plugin(|names| Ok(Box::new(SkillsCatalogPlugin::new(names)?)));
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
            Duration::from_secs(5),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        Self {
            agent,
            model,
            store,
            owned_dirs: vec![cwd.clone()],
            cwd,
            compacting,
        }
    }
    fn config(&self) -> SessionConfig {
        let mut config = SessionConfig {
            cwd: self.cwd.to_string_lossy().into_owned(),
            tools: Some(vec!["execute".into()]),
            tool_mode: dim_agent_runtime::ToolMode::Shell,
            permission_policy: PermissionPolicy {
                preset: PermissionPreset::FullAccess,
                ..Default::default()
            },
            ..SessionConfig::default()
        };
        if self.compacting {
            config.model = ModelSelection {
                provider_id: "mock".into(),
                model_id: "window".into(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            };
        }
        config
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
        for dir in self.owned_dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

async fn local_events(session: &Session) -> Vec<Arc<AgentEvent>> {
    branch_events(session, "main", ..).await.unwrap()
}

const WAIT_GUARD: Duration = Duration::from_secs(60);
const SETTLE_IDLE: Duration = Duration::from_secs(10);
const SETTLE_TICK: Duration = Duration::from_millis(100);

async fn until(
    session: &Session,
    what: &str,
    done: impl Fn(&[Arc<AgentEvent>]) -> bool,
) -> Vec<Arc<AgentEvent>> {
    let mut published = session
        .publication("main")
        .expect("main is a published line")
        .watch();
    tokio::time::timeout(WAIT_GUARD, async {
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
            "timed out waiting for {what}: no publication at sequence {} for {WAIT_GUARD:?}",
            published.borrow().0
        )
    })
}

fn exec_output_bytes(events: &[Arc<AgentEvent>]) -> u64 {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some(data.output_path.as_str()),
            _ => None,
        })
        .map(|path| std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0))
        .sum()
}

async fn until_settled(
    session: &Session,
    what: &str,
    done: impl Fn(&[Arc<AgentEvent>]) -> bool,
) -> Vec<Arc<AgentEvent>> {
    let mut published = session
        .publication("main")
        .expect("main is a published line")
        .watch();
    let started = tokio::time::Instant::now();
    let mut last_growth = started;
    let mut observed = 0u64;
    let mut events;
    loop {
        events = local_events(session).await;
        if done(&events) {
            return events;
        }
        let written = exec_output_bytes(&events);
        if written > observed {
            observed = written;
            last_growth = tokio::time::Instant::now();
        }
        let idle = last_growth.elapsed();
        if idle >= SETTLE_IDLE {
            panic!(
                "timed out waiting for {what}: no new shell output for {idle:?}, \
                 {observed} bytes written: {events:#?}"
            );
        }
        if started.elapsed() >= WAIT_GUARD {
            panic!(
                "timed out waiting for {what}: no settlement within {WAIT_GUARD:?}, \
                 {observed} bytes written, {idle:?} since the last growth: {events:#?}"
            );
        }
        tokio::select! {
            changed = published.changed() => {
                if changed.is_err() {
                    panic!("the branch closed while waiting for {what}: {events:#?}");
                }
            }
            _ = tokio::time::sleep(SETTLE_TICK) => {}
        }
    }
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
        ToolContent::Blocks(_) => panic!("execute returns text"),
    }
}

fn count(events: &[Arc<AgentEvent>], key: &str) -> usize {
    events
        .iter()
        .filter(|event| event.kind.key() == key)
        .count()
}

fn started_titles(events: &[Arc<AgentEvent>]) -> Vec<Option<String>> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some(data.title.clone()),
            _ => None,
        })
        .collect()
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
        .filter_map(|event| {
            Some((
                tag(event, "exec-wake-task:")?,
                tag(event, "exec-wake-result:")?,
            ))
        })
        .collect()
}

fn task_of(result: &ToolResult) -> String {
    let text = text(result);
    let start = text
        .find("Task ID: ")
        .expect("running content names the task")
        + "Task ID: ".len();
    text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
        .collect()
}

fn tool_results(events: &[Arc<AgentEvent>]) -> usize {
    count(events, "step/tool-result")
}

const IDENTITY_ENTRY: &str = r#"<dim-branch-line branch="C" parent="P" source="tool">: which line of this session you are, placed by the runtime at the start of a line's own history. A later block of this name replaces the earlier one; a block carrying `default` is the note a move writes. Both are state about the line, not requests."#;

fn system_text(prompt: &SystemPrompt) -> String {
    match prompt {
        SystemPrompt::Text(text) => text.clone(),
        SystemPrompt::Parts(parts) => parts
            .iter()
            .map(|part| {
                let SystemPromptPart::Text { text, .. } = part;
                text.as_str()
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

async fn last_system(session: &Session, branch: &str) -> String {
    chain_events(session, branch, ..)
        .await
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ModelCall(data) => data.request.system.as_deref().map(system_text),
            _ => None,
        })
        .expect("a model call carries the system")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_minimal_execution_assembly_passes_the_assembly_check() {
    let harness = Harness::new(platform(&[]).await).await;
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
async fn a_line_carries_the_identity_entry_without_the_branch_tool() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    let at = session.sequence("main").unwrap();
    let child = session
        .branch(
            "main".into(),
            at,
            BranchOptions {
                prompt: "review the tests".into(),
                source: BranchSource::Host {
                    operation_id: "test".into(),
                },
                title: None,
            },
        )
        .await
        .expect("the minimal profile opens a host line");
    session
        .submit("go".into(), InputMode::Queue, &child)
        .await
        .unwrap();
    session.idle(&child).await.unwrap();

    let events = chain_events(&session, &child, ..).await.unwrap();
    let opening = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::InputMessage(data) => data.blocks.iter().find_map(|block| match block {
                InputBlock::Raw { text, .. } if text.starts_with("<dim-branch-line") => {
                    Some(text.clone())
                }
                _ => None,
            }),
            _ => None,
        })
        .expect("the line's opening input carries its identity");
    assert!(
        opening.starts_with(&format!(
            "<dim-branch-line branch=\"{child}\" parent=\"main\" source=\"host\">"
        )),
        "{opening}"
    );
    let system = last_system(&session, &child).await;
    assert_eq!(system.matches(IDENTITY_ENTRY).count(), 1, "{system}");
    assert!(
        !system.contains("<dim-branch-lines"),
        "no part writes the roster here, so no entry explains it: {system}"
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_settles_every_admitted_shell_task() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 60", "runInBackground": true}),
            )],
        )
        .await;
    until(&session, "background admission", |events| {
        tool_results(events) == 1
    })
    .await;
    harness
        .run(
            &session,
            &[("execute", json!({"command": "sleep 60", "timeoutMs": 20}))],
        )
        .await;
    until(&session, "occupying admission", |events| {
        count(events, "exec/started") == 2 && tool_results(events) == 2
    })
    .await;
    session.close().await.unwrap();
    let events = local_events(&session).await;
    for start in events.iter().filter_map(|event| match &event.kind {
        EventKind::ExecStarted(data) => Some(data),
        _ => None,
    }) {
        assert_eq!(
            ended(&events)
                .iter()
                .filter(|(_, end)| end.task_id == start.task_id)
                .count(),
            1,
            "admitted task {} must settle exactly once",
            start.task_id
        );
    }
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_persistent_shells_and_environment_refresh_use_current_preferences() {
    let home = scratch("shell-config");
    let config = home.join("exec-shell.json");
    let set_shell = |shell: &str| {
        std::fs::write(
            &config,
            json!({"version":1,"executablePath":shell}).to_string(),
        )
        .unwrap()
    };
    set_shell("/bin/bash");
    let harness = Harness::with_platform(configured_platform(home.clone()), scratch("cwd")).await;
    let session = harness.session().await;
    let alternate = if Path::new("/bin/zsh").is_file() {
        "/bin/zsh"
    } else {
        "/usr/bin/bash"
    };
    set_shell(alternate);
    session
        .line("main")
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::sources::refresh())
        .await
        .unwrap();
    harness
        .run(
            &session,
            &[("execute", json!({"command":"printf 'selected=%s' \"$0\""}))],
        )
        .await;
    session.idle("main").await.unwrap();
    let events = local_events(&session).await;
    let call_results = results(&events);
    let selected = text(call_results.last().unwrap());
    assert!(
        selected.contains(&format!("selected={alternate}")),
        "expected selected={alternate}: {selected}"
    );
    let environment = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::InputMessage(input) => input.blocks.iter().find_map(|block| match block {
                InputBlock::Raw { text, .. }
                    if text.contains("<dim-state source=\"dim/environment/context\">") =>
                {
                    Some(text)
                }
                _ => None,
            }),
            _ => None,
        })
        .unwrap();
    assert!(
        environment.contains(&format!("<shell>{alternate}</shell>")),
        "{environment}"
    );
    set_shell("/bin/bash");
    harness
        .run(
            &session,
            &[("execute", json!({"command":"printf 'retained=%s' \"$0\""}))],
        )
        .await;
    session.idle("main").await.unwrap();
    assert!(
        text(results(&local_events(&session).await).last().unwrap())
            .contains(&format!("retained={alternate}"))
    );
    harness
        .run(&session, &[("execute", json!({"command":"exit 7"}))])
        .await;
    session.idle("main").await.unwrap();
    harness
        .run(
            &session,
            &[("execute", json!({"command":"printf 'reset=%s' \"$0\""}))],
        )
        .await;
    session.idle("main").await.unwrap();
    let events = local_events(&session).await;
    assert!(text(results(&events).last().unwrap()).contains("reset=/bin/bash"));
    harness.shutdown().await;
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn foreground_echo_returns_output() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(&session, &[("execute", json!({"command": "echo hello"}))])
        .await;
    let events = until(&session, "tool result", |events| tool_results(events) == 1).await;
    let result = &results(&events)[0];
    assert!(text(result).contains("hello"), "{}", text(result));
    assert_eq!(result.is_error, None);
    let declared = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ModelCall(data) => data
                .request
                .tools
                .as_ref()?
                .iter()
                .find_map(|tool| (tool.name == "execute").then(|| tool.description.clone())),
            _ => None,
        })
        .unwrap();
    assert!(!declared.to_lowercase().contains("sandbox"), "{declared}");
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shell_execute_schema_requires_a_title_that_runtime_does_not_enforce() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[
                ("execute", json!({"command": "printf 'untitled'"})),
                (
                    "execute",
                    json!({"command": "printf 'titled'", "title": "Check the shell"}),
                ),
            ],
        )
        .await;
    let events = until(&session, "tool results", |events| {
        results(events).len() == 2
    })
    .await;
    let outcomes = results(&events);
    assert_eq!(outcomes[0].is_error, None, "{}", text(&outcomes[0]));
    assert!(
        text(&outcomes[0]).contains("untitled"),
        "{}",
        text(&outcomes[0])
    );
    assert_eq!(outcomes[1].is_error, None, "{}", text(&outcomes[1]));
    assert!(
        text(&outcomes[1]).contains("titled"),
        "{}",
        text(&outcomes[1])
    );

    let schema = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ModelCall(data) => data
                .request
                .tools
                .as_ref()?
                .iter()
                .find(|tool| tool.name == "execute")
                .map(|tool| serde_json::to_value(&tool.input_schema).unwrap()),
            _ => None,
        })
        .expect("the shell session declares execute");
    assert_eq!(schema["required"], json!(["command", "title"]));
    assert_eq!(schema["properties"]["title"]["minLength"], 1);
    assert!(schema["properties"]["title"].get("pattern").is_none());
    assert_eq!(
        schema["properties"]["title"]["description"],
        json!(
            "A 2-5 word noun phrase naming what the command does, such as \"CLI check\" or \"Diff review\", with a capitalized first word; for other languages use a short single-line label, capitalizing the first word where it applies. Shown in the background task list; separate from the command."
        )
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_direct_shell_call_needs_no_title_and_rejects_an_invalid_one_before_starting() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    let shell = session
        .line("main")
        .and_then(|owner| owner.service::<ShellSession>())
        .unwrap();
    let request = |command: &str, title: Option<&str>| ShellCommandRequest {
        command: command.into(),
        title: title.map(str::to_owned),
        context: CallContext {
            turn_id: "title-turn".into(),
            request_id: "title-request".into(),
            call_id: "title-call".into(),
        },
        timeout_ms: 10_000,
        run_in_background: false,
        env: None,
        expected_cwd: None,
    };
    let result = shell
        .run_command(request("printf 'without a title'", None))
        .await
        .unwrap();
    assert!(
        text(&result).contains("without a title"),
        "{}",
        text(&result)
    );
    for title in ["", "  ", "two\nlines", "trailing\n"] {
        let error = shell
            .run_command(request("printf invalid > rejected-title", Some(title)))
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                dim_agent_capabilities::shell::session::ShellCommandError::InvalidTitle { message }
                    if message.contains("nonblank single-line")
            ),
            "{title:?}: {error}"
        );
    }
    assert!(
        !harness.cwd.join("rejected-title").exists(),
        "a rejected title must not start the command"
    );
    assert_eq!(count(&local_events(&session).await, "exec/started"), 0);
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn execute_rejects_an_invalid_title_before_starting_the_command() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[
                (
                    "execute",
                    json!({"command": "printf bad > rejected-blank", "title": "  "}),
                ),
                (
                    "execute",
                    json!({"command": "printf bad > rejected-type", "title": 7}),
                ),
            ],
        )
        .await;
    let events = until(&session, "invalid titles", |events| {
        results(events).len() == 2
    })
    .await;
    let outcomes = results(&events);
    for (outcome, expected) in outcomes.iter().zip(["  ", "7"]) {
        assert_eq!(
            outcome.is_error,
            Some(true),
            "{expected}: {}",
            text(outcome)
        );
        assert!(
            text(outcome).contains("nonblank single-line"),
            "{expected}: {}",
            text(outcome)
        );
    }
    assert!(!harness.cwd.join("rejected-blank").exists());
    assert!(!harness.cwd.join("rejected-type").exists());
    assert_eq!(count(&events, "exec/started"), 0);
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn background_and_occupied_shell_tasks_keep_the_execute_title() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "true", "title": "Backdrop check", "runInBackground": true}),
            )],
        )
        .await;
    let events = until(&session, "background title", |events| {
        count(events, "exec/started") == 1 && tool_results(events) == 1
    })
    .await;
    assert_eq!(started_titles(&events), vec![Some("Backdrop check".into())]);
    until(&session, "background end", |events| {
        ended(events).len() == 1
    })
    .await;
    until(&session, "background wake", |events| {
        !notifications(events).is_empty()
    })
    .await;
    session.idle("main").await.unwrap();

    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 0.5 && echo done", "title": "Timeout check", "timeoutMs": 100}),
            )],
        )
        .await;
    let events = until(&session, "occupied title", |events| {
        count(events, "exec/started") == 2 && tool_results(events) == 2
    })
    .await;
    assert!(
        text(&results(&events)[1]).contains("occupies the shell"),
        "{}",
        text(&results(&events)[1])
    );
    assert_eq!(
        started_titles(&events),
        vec![Some("Backdrop check".into()), Some("Timeout check".into())]
    );
    until(&session, "occupied end", |events| ended(events).len() == 2).await;
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failing_command_reports_exit_code() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[("execute", json!({"command": "sh -c 'exit 3'"}))],
        )
        .await;
    let events = until(&session, "tool result", |events| tool_results(events) == 1).await;
    let result = &results(&events)[0];
    assert_eq!(result.is_error, Some(true));
    assert!(text(result).contains("exit code 3"), "{}", text(result));
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn state_persists_across_calls() {
    let harness = Harness::new(platform(&[]).await).await;
    std::fs::create_dir(harness.cwd.join("child")).unwrap();
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[
                ("execute", json!({"command": "export FOO=bar && cd child"})),
                ("execute", json!({"command": "echo $FOO && pwd"})),
            ],
        )
        .await;
    let events = until(&session, "tool results", |events| {
        results(events).len() == 2
    })
    .await;
    let result = &results(&events)[1];
    assert!(text(result).contains("bar"), "{}", text(result));
    assert!(
        text(result).contains(&*harness.cwd.join("child").to_string_lossy()),
        "{}",
        text(result)
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn background_task_returns_task_id_and_completes() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "true", "runInBackground": true}),
            )],
        )
        .await;
    let events = until(&session, "exec started", |events| {
        count(events, "exec/started") == 1 && tool_results(events) == 1
    })
    .await;
    let result = &results(&events)[0];
    let task_id = task_of(result);
    assert!(!task_id.is_empty());
    assert!(
        text(result).contains("Background command started."),
        "{}",
        text(result)
    );

    let events = until(&session, "exec ended", |events| ended(events).len() == 1).await;
    let (end_event, end) = &ended(&events)[0];
    assert_eq!(end.status, ExecStatus::Completed);
    assert_eq!(end.task_id, task_id);
    let start = events
        .iter()
        .find(|event| {
            matches!(&event.kind,
        EventKind::ExecStarted(data) if data.task_id == task_id)
        })
        .unwrap();
    assert!(
        start.sequence < end_event.sequence,
        "completion preceded admission"
    );

    let events = until(&session, "wake", |events| !notifications(events).is_empty()).await;
    assert_eq!(
        notifications(&events),
        vec![(task_id.clone(), end_event.id.clone())]
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeout_occupies_shell_and_wakes() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 0.5 && echo done", "timeoutMs": 100}),
            )],
        )
        .await;
    let events = until(&session, "exec started", |events| {
        count(events, "exec/started") == 1 && tool_results(events) == 1
    })
    .await;
    let result = &results(&events)[0];
    let task_id = task_of(result);
    assert!(!task_id.is_empty());
    assert!(
        text(result).contains("occupies the shell"),
        "{}",
        text(result)
    );

    let events = until(&session, "exec ended", |events| ended(events).len() == 1).await;
    let (end_event, end) = &ended(&events)[0];
    assert_eq!(end.status, ExecStatus::Completed);
    assert_eq!(end.task_id, task_id);

    let events = until(&session, "wake", |events| !notifications(events).is_empty()).await;
    assert_eq!(
        notifications(&events),
        vec![(task_id.clone(), end_event.id.clone())]
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_after_the_occupying_command_ends_runs() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 0.4 && echo occupied", "timeoutMs": 100}),
            )],
        )
        .await;
    let events = until(&session, "occupying admission", |events| {
        count(events, "exec/started") == 1 && tool_results(events) == 1
    })
    .await;
    assert!(
        text(&results(&events)[0]).contains("occupies the shell"),
        "{}",
        text(&results(&events)[0])
    );
    until(&session, "occupying wake", |events| {
        !notifications(events).is_empty()
    })
    .await;
    harness
        .run(&session, &[("execute", json!({"command": "echo next"}))])
        .await;
    let events = until(&session, "next result", |events| tool_results(events) == 2).await;
    let result = &results(&events)[1];
    assert!(text(result).contains("next"), "{}", text(result));
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handed_off_command_keeps_its_exit_code() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 0.3; sh -c 'exit 7'", "timeoutMs": 100}),
            )],
        )
        .await;
    let events = until(&session, "occupying admission", |events| {
        count(events, "exec/started") == 1 && tool_results(events) == 1
    })
    .await;
    let task_id = task_of(&results(&events)[0]);
    let events = until(&session, "exec ended", |events| ended(events).len() == 1).await;
    let (_, end) = &ended(&events)[0];
    assert_eq!(end.task_id, task_id);
    assert_eq!(end.status, ExecStatus::Failed);
    let fields = end.result.structured_content.as_ref().unwrap();
    assert_eq!(fields.get("exitCode").and_then(Value::as_i64), Some(7));
    assert_eq!(
        fields.get("summary").and_then(Value::as_str),
        Some("Command exited with code 7.")
    );
    assert!(
        text(&end.result).contains("Command exited with code 7."),
        "{}",
        text(&end.result)
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detached_job_keeps_its_exit_code() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sh -c 'exit 7'", "runInBackground": true}),
            )],
        )
        .await;
    let events = until(&session, "exec started", |events| tool_results(events) == 1).await;
    let task_id = task_of(&results(&events)[0]);
    let events = until(&session, "exec ended", |events| ended(events).len() == 1).await;
    let (_, end) = &ended(&events)[0];
    assert_eq!(end.task_id, task_id);
    assert_eq!(end.status, ExecStatus::Failed);
    let fields = end.result.structured_content.as_ref().unwrap();
    assert_eq!(fields.get("exitCode").and_then(Value::as_i64), Some(7));
    assert_eq!(
        fields.get("summary").and_then(Value::as_str),
        Some("Command exited with code 7.")
    );
    assert!(
        text(&end.result).contains("Command exited with code 7."),
        "{}",
        text(&end.result)
    );

    let stop = session
        .line("main")
        .and_then(|line| {
            line.service::<dim_agent_capabilities::workspace_tools::background::BackgroundExec>()
        })
        .unwrap();
    let stopped = stop.stop(task_id.clone()).await.unwrap();
    let stopped_fields = stopped.result.structured_content.as_ref().unwrap();
    assert_eq!(
        stopped_fields.get("exitCode").and_then(Value::as_i64),
        Some(7)
    );
    assert_eq!(
        stopped_fields.get("summary").and_then(Value::as_str),
        Some("Command exited with code 7.")
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_background_task() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    let pid_file = harness.cwd.join("bg.pid");
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({
                    "command": format!("sh -c 'sleep 100 & echo $! > {}; wait'", pid_file.display()),
                    "runInBackground": true
                }),
            )],
        )
        .await;
    let events = until(&session, "start", |events| count(events, "turn/end") == 1).await;
    let task_id = task_of(&results(&events)[0]);
    let pid = pid_in(&pid_file).await;

    let stop = session
        .line("main")
        .and_then(|line| {
            line.service::<dim_agent_capabilities::workspace_tools::background::BackgroundExec>()
        })
        .unwrap();
    let ended = stop.stop(task_id.clone()).await.unwrap();
    assert_eq!(ended.status, ExecStatus::Cancelled);
    assert!(gone(&pid).await);
    let repeated = stop.stop(task_id).await.unwrap();
    assert_eq!(repeated.status, ExecStatus::Cancelled);
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_an_occupying_command_returns_and_the_shell_keeps_working() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[("execute", json!({"command": "sleep 60", "timeoutMs": 100}))],
        )
        .await;
    let events = until(&session, "occupying admission", |events| {
        count(events, "exec/started") == 1 && tool_results(events) == 1
    })
    .await;
    let task_id = task_of(&results(&events)[0]);

    let stop = session
        .line("main")
        .and_then(|line| {
            line.service::<dim_agent_capabilities::workspace_tools::background::BackgroundExec>()
        })
        .unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), stop.stop(task_id.clone()))
        .await
        .expect("the stop returns once the owner confirms the terminal")
        .unwrap();
    assert_eq!(ended.task_id, task_id);
    assert_eq!(ended.status, ExecStatus::Failed);

    harness
        .run(
            &session,
            &[("execute", json!({"command": "echo after-stop"}))],
        )
        .await;
    let events = until(&session, "next result", |events| tool_results(events) == 2).await;
    let result = &results(&events)[1];
    assert!(text(result).contains("after-stop"), "{}", text(result));
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_a_command_that_ignores_the_interrupt_leaves_no_process() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    let pid_file = harness.cwd.join("stubborn.pid");
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({
                    "command": format!(
                        "sh -c 'echo $$ > {}; trap \"\" INT TERM HUP; while true; do sleep 1; done'",
                        pid_file.display()
                    ),
                    "timeoutMs": 100
                }),
            )],
        )
        .await;
    let events = until(&session, "occupying admission", |events| {
        count(events, "exec/started") == 1 && tool_results(events) == 1
    })
    .await;
    let task_id = task_of(&results(&events)[0]);
    let pid = pid_in(&pid_file).await;

    let stop = session
        .line("main")
        .and_then(|line| {
            line.service::<dim_agent_capabilities::workspace_tools::background::BackgroundExec>()
        })
        .unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), stop.stop(task_id.clone()))
        .await
        .expect("the stop returns once the owner confirms the terminal")
        .unwrap();
    assert_eq!(ended.task_id, task_id);
    assert_eq!(ended.status, ExecStatus::Failed);
    let path = if cfg!(target_os = "macos") {
        " the foreground-group signal did not release it"
    } else {
        ""
    };
    assert!(gone(&pid).await, "process {pid} survived the stop;{path}");
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_shell_still_initializes() {
    let Some(platform) = zsh_platform() else {
        return;
    };
    let harness = Harness::new(platform).await;
    std::fs::write(harness.cwd.join(".zshrc"), "preexec() { sleep 1.5; }\n").unwrap();
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[("execute", json!({"command": "printf 'ready'"}))],
        )
        .await;
    let events = until(&session, "result", |events| tool_results(events) == 1).await;
    let call_results = results(&events);
    let result = text(&call_results[0]);
    assert!(result.contains("ready"), "{result}");
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_a_session_releases_an_occupying_command() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    let pid_file = harness.cwd.join("closing.pid");
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({
                    "command": format!(
                        "sh -c 'echo $$ > {}; trap \"\" INT TERM HUP; while true; do sleep 1; done'",
                        pid_file.display()
                    ),
                    "timeoutMs": 100
                }),
            )],
        )
        .await;
    let events = until(&session, "occupying admission", |events| {
        count(events, "exec/started") == 1 && tool_results(events) == 1
    })
    .await;
    let task_id = task_of(&results(&events)[0]);
    let pid = pid_in(&pid_file).await;

    session.close().await.unwrap();
    let events = local_events(&session).await;
    let (_, end) = ended(&events)
        .into_iter()
        .find(|(_, data)| data.task_id == task_id)
        .expect("closing publishes the occupying task's terminal");
    assert_eq!(end.status, ExecStatus::Failed);
    let path = if cfg!(target_os = "macos") {
        " the foreground-group signal did not release it"
    } else {
        ""
    };
    assert!(
        gone(&pid).await,
        "process {pid} survived the Session close;{path}"
    );
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_startup_consumer_cannot_skip_the_init() {
    let Some(platform) = zsh_platform() else {
        return;
    };
    let harness = Harness::new(platform).await;
    std::fs::write(
        harness.cwd.join(".zshrc"),
        r#"HISTFILE=/tmp/dim-consumer-history
__dim_buf=
while true; do
  read -k 1 __dim_ch || break
  __dim_buf+=$__dim_ch
  if [[ $__dim_buf == *"eval $'"* && $__dim_buf == *"'; " ]]; then
    break
  fi
done
"#,
    )
    .unwrap();
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "printf 'histfile=%s' \"${HISTFILE-unset}\""}),
            )],
        )
        .await;
    let events = until(&session, "result", |events| tool_results(events) == 1).await;
    let call_results = results(&events);
    let result = text(&call_results[0]);
    assert!(result.contains("histfile=unset"), "{result}");
    session.close().await.unwrap();
    harness.shutdown().await;
}

fn zsh_platform() -> Option<HostFacts> {
    let zsh = "/bin/zsh";
    if !Path::new(zsh).is_file() {
        return None;
    }
    let runtime = ExecShellRuntime {
        executable_path: zsh.into(),
        edition: ShellEdition::Zsh,
        source: ShellSource::Fallback,
        output_encoding: OutputEncoding::Utf8,
    };
    let mut facts = HostFacts::from_process(ShellStatus::Available(runtime)).unwrap();
    facts.execution = Some(Arc::new(ExecutionSettings::fixed(Switches::default())));
    Some(facts)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shell_exit_settles_tasks() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(&session, &[("execute", json!({"command": "exit 7"}))])
        .await;
    let events = until(&session, "tool result", |events| tool_results(events) == 1).await;
    let result = &results(&events)[0];
    assert!(
        text(result).contains("[shell exited: code 7]"),
        "{}",
        text(result)
    );

    harness
        .run(&session, &[("execute", json!({"command": "echo after"}))])
        .await;
    let events = until(&session, "reset", |events| tool_results(events) == 2).await;
    let result = &results(&events)[1];
    assert!(text(result).contains("after"), "{}", text(result));
    assert!(
        text(result).contains("[shell was reset]"),
        "{}",
        text(result)
    );
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "exec /bin/sh -c 'exec </dev/null >/dev/null 2>&1; sleep 0.2; exit 7'"}),
            )],
        )
        .await;
    let events = until(&session, "exit after EOF", |events| {
        tool_results(events) == 3
    })
    .await;
    let result = &results(&events)[2];
    assert!(
        text(result).contains("[shell exited: code 7]"),
        "{}",
        text(result)
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn completion_markers_stay_out_of_captures() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    let background = json!({"command": "sleep 0.2", "runInBackground": true});

    harness
        .run(&session, &[("execute", background.clone())])
        .await;
    until(&session, "start", |events| tool_results(events) == 1).await;
    harness
        .run(
            &session,
            &[("execute", json!({"command": "sleep 0.6 && echo fg"}))],
        )
        .await;
    let events = until(&session, "foreground", |events| tool_results(events) == 2).await;
    let result = &results(&events)[1];
    assert!(text(result).contains("fg"), "{}", text(result));
    assert!(!text(result).contains("__DIM_"), "{}", text(result));

    harness.run(&session, &[("execute", background)]).await;
    until(&session, "start", |events| tool_results(events) == 3).await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 0.6 && echo occ", "timeoutMs": 100}),
            )],
        )
        .await;
    let events = until(&session, "occupying end", |events| ended(events).len() == 3).await;
    let occupying = task_of(&results(&events)[3]);
    let (_, end) = ended(&events)
        .into_iter()
        .find(|(_, data)| data.task_id == occupying)
        .unwrap();
    assert_eq!(end.status, ExecStatus::Completed);
    assert!(text(&end.result).contains("occ"), "{}", text(&end.result));
    let output_path = end.result.structured_content.as_ref().unwrap()["outputPath"]
        .as_str()
        .unwrap()
        .to_owned();
    let output = std::fs::read_to_string(output_path).unwrap();
    assert!(output.contains("occ"), "{output}");
    assert!(!output.contains("__DIM_"), "{output}");
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn occupying_task_settles_after_large_output() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 0.3 && seq 1 30000 && echo tail", "timeoutMs": 100}),
            )],
        )
        .await;
    let events = until(&session, "exec ended", |events| ended(events).len() == 1).await;
    let (_, end) = &ended(&events)[0];
    assert_eq!(end.status, ExecStatus::Completed);
    let output_path = end.result.structured_content.as_ref().unwrap()["outputPath"]
        .as_str()
        .unwrap()
        .to_owned();
    let output = std::fs::read_to_string(output_path).unwrap();
    assert!(
        output.ends_with("30000\ntail\n"),
        "{}",
        &output[output.len() - 100..]
    );
    assert!(!output.contains("__DIM_"));
    session.close().await.unwrap();
    harness.shutdown().await;
}

const SHELL_RETAINED_KIB: usize = 64;

fn occupying_burst() -> String {
    const PTY_READ_KIB: usize = 4;
    let kib_lines = SHELL_RETAINED_KIB + PTY_READ_KIB;
    format!(r#"printf "%01023d\n" $(seq 1 {kib_lines}); sleep 1.2; echo burst-tail"#)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn occupying_task_settles_when_the_output_bursts_past_the_retained_window() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({
                    "command": occupying_burst(),
                    "timeoutMs": 100
                }),
            )],
        )
        .await;
    let events = until_settled(&session, "exec wake", |events| {
        !notifications(events).is_empty()
    })
    .await;
    assert_eq!(ended(&events).len(), 1, "exactly one exec/ended");
    let (_, end) = &ended(&events)[0];
    assert_eq!(end.status, ExecStatus::Completed);
    let output_path = end.result.structured_content.as_ref().unwrap()["outputPath"]
        .as_str()
        .unwrap()
        .to_owned();
    let output = std::fs::read_to_string(output_path).unwrap();
    assert!(output.len() > SHELL_RETAINED_KIB * 1024);
    assert!(output.lines().count() > SHELL_RETAINED_KIB);
    assert!(
        output.ends_with("burst-tail\n"),
        "{}",
        &output[output.len() - 100..]
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_occupying_burst_settles_while_a_background_job_runs() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 3; echo done", "runInBackground": true}),
            )],
        )
        .await;
    let events = until(&session, "job start", |events| tool_results(events) == 1).await;
    let job = task_of(&results(&events)[0]);

    harness
        .run(
            &session,
            &[(
                "execute",
                json!({
                    "command": occupying_burst(),
                    "timeoutMs": 100
                }),
            )],
        )
        .await;
    let events = until(&session, "burst start", |events| tool_results(events) == 2).await;
    let occupying = task_of(&results(&events)[1]);
    assert!(
        text(&results(&events)[1]).contains("occupies the shell"),
        "{}",
        text(&results(&events)[1])
    );

    let events = until_settled(&session, "both ends", |events| ended(events).len() == 2).await;
    let ends = ended(&events);
    for (task, expected) in [(&job, "done"), (&occupying, "burst-tail\n")] {
        let (_, end) = ends
            .iter()
            .find(|(_, data)| &data.task_id == task)
            .unwrap_or_else(|| panic!("task {task} never ended: {:#?}", ended(&events)));
        assert_eq!(end.status, ExecStatus::Completed, "{}", end.task_id);
        assert!(
            text(&end.result).contains(expected),
            "{}",
            text(&end.result)
        );
    }
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_foreground_result_past_the_limit_keeps_the_earliest_bytes() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(&session, &[("execute", json!({"command": "seq 1 30000"}))])
        .await;
    let events = until(&session, "tool result", |events| tool_results(events) == 1).await;
    let result = &results(&events)[0];
    let text = text(result);
    assert!(
        text.starts_with("1\n2\n3\n"),
        "{}",
        &text[..100.min(text.len())]
    );
    assert!(
        text.contains("[Output truncated: ") && text.contains(" bytes omitted]"),
        "{}",
        &text[text.len() - 200..]
    );
    assert!(!text.contains("__DIM_"), "{}", &text[..100]);
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_converts_before_its_output_writes_only_the_command_output() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 0.1; echo first; echo second", "timeoutMs": 0}),
            )],
        )
        .await;
    let events = until(&session, "exec ended", |events| ended(events).len() == 1).await;
    let (_, end) = &ended(&events)[0];
    assert_eq!(end.status, ExecStatus::Completed);
    let output_path = end.result.structured_content.as_ref().unwrap()["outputPath"]
        .as_str()
        .unwrap()
        .to_owned();
    let output = std::fs::read_to_string(output_path).unwrap();
    assert_eq!(output, "first\nsecond\n");
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shell_exit_kills_background_jobs() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    let pid_file = harness.cwd.join("bg.pid");
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({
                    "command": format!("sh -c 'sleep 100 & echo $! > {}; wait'", pid_file.display()),
                    "runInBackground": true
                }),
            )],
        )
        .await;
    let events = until(&session, "start", |events| tool_results(events) == 1).await;
    let task_id = task_of(&results(&events)[0]);
    let pid = pid_in(&pid_file).await;

    harness
        .run(&session, &[("execute", json!({"command": "exit 7"}))])
        .await;
    let events = until(&session, "job settled", |events| ended(events).len() == 1).await;
    let (_, end) = &ended(&events)[0];
    assert_eq!(end.task_id, task_id);
    assert_eq!(end.status, ExecStatus::Failed);
    assert!(
        text(&end.result).contains("shell exited"),
        "{}",
        text(&end.result)
    );
    assert!(
        gone(&pid).await,
        "background process {pid} survived the shell exit: result={:?}, process={:?}",
        end.result,
        std::process::Command::new("ps")
            .args(["-o", "pid=,ppid=,pgid=,stat=,comm=", "-p", &pid])
            .output()
            .map(|output| (
                output.status,
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ))
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_term_ignoring_job_is_gone_before_its_terminal() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    let pid_file = harness.cwd.join("ignoring.pid");
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({
                    "command": format!(
                        "sh -c 'trap \"\" TERM; echo $$ > {}; sleep 60'",
                        pid_file.display()
                    ),
                    "runInBackground": true
                }),
            )],
        )
        .await;
    let events = until(&session, "start", |events| tool_results(events) == 1).await;
    let task_id = task_of(&results(&events)[0]);
    let pid = pid_in(&pid_file).await;

    harness
        .run(&session, &[("execute", json!({"command": "exit 7"}))])
        .await;
    let events = until(&session, "job settled", |events| ended(events).len() == 1).await;
    let (_, end) = &ended(&events)[0];
    assert_eq!(end.task_id, task_id);
    assert_eq!(end.status, ExecStatus::Failed);
    assert!(
        !alive(&pid),
        "process {pid} was alive when its terminal was published: result={:?}",
        end.result
    );
    assert!(
        gone(&pid).await,
        "background process {pid} survived the shell exit: result={:?}, process={:?}",
        end.result,
        std::process::Command::new("ps")
            .args(["-o", "pid=,ppid=,pgid=,stat=,comm=", "-p", &pid])
            .output()
            .map(|output| (
                output.status,
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ))
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn execute_declares_the_command_it_ran_in_the_digest() {
    let harness = Harness::new_compacting(platform(&[]).await).await;
    let session = harness.session().await;
    let command = "printf 'line\\n'; (exit 3)";
    harness
        .model
        .push(&[("execute", json!({"command": command}))]);
    let mut input = InputMessageData::text("x".repeat(8_000), Some(InputMode::Queue));
    input
        .blocks
        .push(dim_agent_capabilities::context::block::raw(
            "previous build output\n".repeat(200),
            None,
        ));
    session.input(input, "main").await.unwrap();
    session.idle("main").await.unwrap();
    let events = until(&session, "the command", |events| tool_results(events) == 1).await;
    let result = &results(&events)[0];
    assert!(
        text(result).contains("[Command finished with exit code 3]"),
        "{}",
        text(result)
    );
    let declared = ToolEffect::CommandRun {
        command: command.into(),
        exit_code: Some(3),
        signal: None,
    };
    assert_eq!(result.effects, Some(vec![declared.clone()]));

    session
        .submit("next".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    session.idle("main").await.unwrap();
    let (compaction, events) = compaction_support::compact_now(&session).await;
    let (entries, replacement) = compaction_support::digest(&events, compaction);
    let entries = entries.expect("the digest lists the command");
    assert_eq!(entries.entries, vec![declared]);
    assert!(!entries.dropped);
    let rendered = compaction_support::message_text(&replacement[1]);
    assert!(
        rendered.contains("ran exit 3: printf 'line\\\\n'; (exit 3)"),
        "{rendered}"
    );
    session.close().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restoring_shell_exec_prefixes_settles_orphans_and_reposts_only_missing_wakes() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    session.idle("main").await.unwrap();
    assert!(session.unload_if_idle().await.unwrap());
    let key = TimelineKey {
        session_id: session.id().into(),
        branch_id: "main".into(),
    };
    let output = harness.cwd.join("partial.log");
    std::fs::write(&output, "partial output").unwrap();
    let marker = harness.cwd.join("must-not-run");
    let description = format!("touch {}", marker.display());
    let started = |task: &str| {
        EventKind::ExecStarted(ExecStartedData {
            turn_id: "old-turn".into(),
            request_id: "old-request".into(),
            call_id: task.into(),
            task_id: task.into(),
            description: format!("{description} # {task}"),
            title: None,
            output_path: output.to_string_lossy().into_owned(),
            env: None,
        })
    };
    let end = |task: &str, status| {
        EventKind::ExecEnded(ExecEndedData {
            task_id: task.into(),
            status,
            result: ToolResult::text("already finished"),
        })
    };
    let drafts = vec![
        EventDraft::from(started("exec-orphan")),
        EventDraft::from(started("exec-lost")),
        EventDraft::from(end("exec-lost", ExecStatus::Completed)),
        EventDraft::from(started("exec-cancelled")),
        EventDraft::from(end("exec-cancelled", ExecStatus::Cancelled)),
    ];
    let mut sequence = harness.store.head(&key).await.unwrap();
    for draft in drafts {
        sequence += 1;
        let event = Arc::new(AgentEvent {
            id: uuid::Uuid::new_v4().to_string(),
            sequence,
            create_at: 0,
            tags: draft.tags,
            parent_call_id: None,
            kind: draft.kind,
        });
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
    let restored = harness
        .agent
        .restore_session(session.id().to_owned(), Default::default())
        .await
        .unwrap();
    let events = until(
        &restored,
        "shell recovery terminals and notices",
        |events| {
            events
                .iter()
                .filter(|e| matches!(e.kind, EventKind::ExecEnded(_)))
                .count()
                == 3
                && notifications(events).len() == 2
        },
    )
    .await;
    let ends = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ExecEnded(data) => Some(data),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        ends.iter()
            .find(|end| end.task_id == "exec-orphan")
            .unwrap()
            .status,
        ExecStatus::Failed
    );
    assert_eq!(
        ends.iter()
            .find(|end| end.task_id == "exec-lost")
            .unwrap()
            .status,
        ExecStatus::Completed
    );
    assert_eq!(
        ends.iter()
            .find(|end| end.task_id == "exec-cancelled")
            .unwrap()
            .status,
        ExecStatus::Cancelled
    );
    assert!(
        notifications(&events)
            .iter()
            .all(|(task, _)| task != "exec-cancelled")
    );
    for task in ["exec-orphan", "exec-lost"] {
        let tag = format!("exec-wake-task:{task}");
        let notice = events
            .iter()
            .find(|event| {
                event.tags.iter().flatten().any(|value| value == &tag)
                    && matches!(event.kind, EventKind::InputMessage(_))
            })
            .expect("each recovered task has a notice");
        let EventKind::InputMessage(input) = &notice.kind else {
            unreachable!();
        };
        let expected = format!("{description} # {task}");
        assert!(
            input.blocks.iter().any(|block| matches!(block,
                InputBlock::Raw { text, .. } if text.contains(&expected)
            )),
            "the notice must contain its own stored command description: {task}"
        );
    }
    assert!(
        !marker.exists(),
        "restoration must not execute a historical command"
    );
    assert_eq!(std::fs::read_to_string(&output).unwrap(), "partial output");
    restored.idle("main").await.unwrap();
    assert!(restored.unload_if_idle().await.unwrap());
    let again = harness
        .agent
        .restore_session(session.id().to_owned(), Default::default())
        .await
        .unwrap();
    again.idle("main").await.unwrap();
    let again_events = local_events(&again).await;
    assert_eq!(
        notifications(&again_events),
        notifications(&events),
        "reported ends must not wake twice"
    );
    assert_eq!(
        again_events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::ExecEnded(_)))
            .count(),
        3
    );
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restarting_exec_recovery_settles_the_live_shell_before_rebuilding() {
    let harness = Harness::new(platform(&[]).await).await;
    let session = harness.session().await;
    harness
        .run(
            &session,
            &[(
                "execute",
                json!({"command": "sleep 60", "runInBackground": true}),
            )],
        )
        .await;
    let before = until(&session, "live shell admission", |events| {
        count(events, "exec/started") == 1 && tool_results(events) == 1
    })
    .await;
    assert!(ended(&before).is_empty());
    session.idle("main").await.unwrap();
    let plugins = session.branch_diagnostics("main").unwrap().plugins;
    let shell = plugins
        .iter()
        .find(|plugin| plugin.name == "ShellSession")
        .unwrap();
    let shell_generation = shell.generation;
    let mut shell_state = harness.agent.root().view(shell.id).unwrap().watch();
    let recovery = plugins
        .iter()
        .find(|plugin| plugin.name == "BackgroundExec")
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        harness.agent.root().view(recovery.id).unwrap().restart(),
    )
    .await
    .unwrap()
    .unwrap();
    let after = until(&session, "old shell settlement", |events| {
        ended(events).len() == 1 && notifications(events).len() == 1
    })
    .await;
    assert_eq!(ended(&after)[0].1.status, ExecStatus::Failed);
    assert_eq!(count(&after, "exec/started"), 1);
    assert!(
        text(&ended(&after)[0].1.result).contains("shell reset"),
        "the live shell must settle before recovery inspects history: {}",
        text(&ended(&after)[0].1.result)
    );
    {
        let ready = tokio::time::timeout(
            Duration::from_secs(10),
            shell_state.wait_for(|state| {
                state.generation > shell_generation
                    && matches!(
                        state.state,
                        rutis::host::FiberState::Active | rutis::host::FiberState::Failed
                    )
            }),
        )
        .await
        .expect("the dependent ShellSession completes its new generation")
        .expect("the dependent ShellSession remains mounted");
        assert_eq!(ready.state, rutis::host::FiberState::Active, "{ready:?}");
    }
    session.idle("main").await.unwrap();
    harness
        .run(
            &session,
            &[("execute", json!({"command": "printf new-generation"}))],
        )
        .await;
    session.idle("main").await.unwrap();
    let final_events = local_events(&session).await;
    assert_eq!(ended(&final_events).len(), 1);
    assert_eq!(notifications(&final_events), notifications(&after));
    assert!(
        text(results(&final_events).last().unwrap()).contains("new-generation"),
        "the new generation must execute: {:?}",
        results(&final_events).last().unwrap()
    );
    harness.shutdown().await;
}
