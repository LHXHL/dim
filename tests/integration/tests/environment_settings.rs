use crate::local_support;

use dim_agent_capabilities::{
    execution_settings::{ExecutionSettings, Switches},
    host::HostError,
    settings::{SettingsChanged, SettingsScope, settings_changes},
};
use dim_agent_runtime::BranchOptions;
use dim_agent_runtime::Session;
use dim_agent_runtime::SessionLines;
use dim_agent_types::{BranchSource, EventKind, InputBlock};
use local_support::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn changed(env: &Env, revision: &str) {
    env.root
        .emit(SettingsChanged {
            name: settings_changes("execution"),
            source: "execution".into(),
            scope: SettingsScope::User,
            revision: revision.into(),
        })
        .unwrap();
}

struct Execution(Arc<Mutex<Switches>>);
impl Execution {
    fn host(&self) -> Arc<ExecutionSettings> {
        let settings = self.0.clone();
        Arc::new(ExecutionSettings::from_read(move |_| {
            let settings = settings.lock().unwrap().clone();
            Box::pin(async move { Ok(settings) })
        }))
    }
}
impl Execution {
    fn set(&self, settings: Switches) {
        *self.0.lock().unwrap() = settings;
    }
}

async fn until_block(session: &Session, needle: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let found = inputs(session)
                .await
                .iter()
                .flat_map(|input| &input.blocks)
                .any(|block| {
                    let dim_agent_types::InputBlock::Raw { text, .. } = block;
                    text.contains(needle)
                });
            if found {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("execution settings were adopted");
}

fn available_backend_env(dirs: &Dirs) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let bin = dirs.dir("bin");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bwrap = bin.join("bwrap");
        std::fs::write(&bwrap, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    vec![("PATH".into(), bin.into_os_string())]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn execution_state_is_adopted_and_unchanged_values_do_not_duplicate() {
    let dirs = Dirs::new();
    let cwd = dirs.dir("work");
    let execution = Arc::new(Execution(Arc::new(Mutex::new(Switches::unsandboxed()))));
    let env = env(
        &dirs,
        Options {
            execution: Some(execution.host()),
            platform_env: available_backend_env(&dirs),
            ..Options::default()
        },
    )
    .await;
    let session = env.session(&cwd, "").await.unwrap();

    until_block(
        &session,
        "<dim-state source=\"dim/settings/execution\">New local commands run without a sandbox",
    )
    .await;
    run(&session, "hello").await;
    let text = request_text(requests(&session).await.last().unwrap());
    assert!(
        text.contains(
            "<dim-state source=\"dim/settings/execution\">New local commands run without a sandbox, with the host user's access. A persistent shell or background command that started earlier can keep the boundary it started with.</dim-state>"
        ),
        "{text}"
    );

    execution.set(Switches {
        sandbox: true,
        network: false,
        strict: false,
        env: Vec::new(),
    });
    changed(&env, "1");
    run(&session, "sandbox").await;
    until_block(&session, "Network: off").await;
    run(&session, "after").await;
    let text = request_text(requests(&session).await.last().unwrap());
    assert!(
        text.contains(
            "<dim-state source=\"dim/settings/execution\">New local commands run in a sandbox. Writable: the workspace, its active worktrees, $TMPDIR and granted paths. Readable: everything except credential stores such as ~/.ssh and ~/.config/gh, unless granted. Network: off by user setting; retrying does not help."
        ),
        "{text}"
    );
    assert_eq!(
        text.matches("Network: off").count(),
        1,
        "an unchanged value must not write another block:\n{text}"
    );

    execution.set(Switches {
        sandbox: true,
        network: true,
        strict: false,
        env: Vec::new(),
    });
    changed(&env, "2");
    run(&session, "network").await;
    until_block(&session, "Network: on").await;
    run(&session, "after-network").await;
    let text = request_text(requests(&session).await.last().unwrap());
    assert!(
        text.contains("New local commands run in a sandbox. Writable: the workspace, its active worktrees, $TMPDIR and granted paths. Readable: everything except credential stores such as ~/.ssh and ~/.config/gh, unless granted. Network: on"),
        "{text}"
    );

    execution.set(Switches::unsandboxed());
    changed(&env, "3");
    run(&session, "off").await;
    until_block(&session, "New local commands run without a sandbox").await;
    run(&session, "after-off").await;
    let text = request_text(requests(&session).await.last().unwrap());
    assert!(
        text.contains(
            "<dim-state source=\"dim/settings/execution\">New local commands run without a sandbox, with the host user's access. A persistent shell or background command that started earlier can keep the boundary it started with.</dim-state>"
        ),
        "{text}"
    );

    env.agent.close().await.unwrap();
}

struct Held {
    settings: Switches,
    open: tokio::sync::watch::Sender<bool>,
}
impl Held {
    fn new(settings: Switches) -> Arc<Self> {
        Arc::new(Self {
            settings,
            open: tokio::sync::watch::channel(false).0,
        })
    }
    fn host(self: &Arc<Self>) -> Arc<ExecutionSettings> {
        let held = self.clone();
        Arc::new(ExecutionSettings::from_read(move |cancel| {
            let held = held.clone();
            Box::pin(async move {
                let mut open = held.open.subscribe();
                tokio::select! {
                    _ = cancel.cancelled() => Err(HostError::failed("cancelled")),
                    _ = async {
                        while !*open.borrow() {
                            if open.changed().await.is_err() {
                                return;
                            }
                        }
                    } => Ok(held.settings.clone()),
                }
            })
        }))
    }
    fn release(&self) {
        self.open.send_replace(true);
    }
}

async fn settings_snapshots(session: &Session, branch: &str) -> Vec<String> {
    dim_agent_runtime::testing::branch_events(session, branch, ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputMessage(data) => {
                let InputBlock::Raw { text, .. } = data.blocks.first()?;
                text.starts_with("<dim-state source=\"dim/settings/execution\">")
                    .then(|| text.clone())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_settings_read_never_holds_a_branch_open() {
    let dirs = Dirs::new();
    let cwd = dirs.dir("work");
    let held = Held::new(Switches {
        sandbox: true,
        network: false,
        strict: false,
        env: Vec::new(),
    });
    let platform_env = available_backend_env(&dirs);
    let store = Arc::new(dim_agent_runtime::MemoryTimelineStore::default());
    let options = || Options {
        store: Some(store.clone()),
        execution: Some(held.host()),
        platform_env: platform_env.clone(),
        ..Options::default()
    };
    let first = env(&dirs, options()).await;
    let session = first
        .session(&cwd, "")
        .await
        .expect("the session opens while the settings read is held");
    let id = session.id().to_owned();
    let at = session.sequence("main").unwrap();
    let line = session
        .branch(
            "main".into(),
            at,
            BranchOptions {
                prompt: "line work".into(),
                source: BranchSource::Host {
                    operation_id: "held-settings".into(),
                },
                title: None,
            },
        )
        .await
        .expect("a line opens while the settings read is held");
    for branch in ["main", line.as_str()] {
        assert_eq!(
            settings_snapshots(&session, branch).await.len(),
            0,
            "a held read appends no snapshot to {branch}"
        );
    }
    first.agent.close().await.unwrap();

    let second = env(&dirs, options()).await;
    let session = second
        .agent
        .restore_session(id, Default::default())
        .await
        .expect("the session restores while the settings read is held");
    assert_eq!(
        settings_snapshots(&session, "main").await.len(),
        0,
        "the held read appends nothing during the restore"
    );
    held.release();
    until_block(
        &session,
        "<dim-state source=\"dim/settings/execution\">New local commands run in a sandbox. Writable: the workspace, its active worktrees, $TMPDIR and granted paths. Readable: everything except credential stores such as ~/.ssh and ~/.config/gh, unless granted. Network: off",
    )
    .await;
    assert_eq!(
        settings_snapshots(&session, "main").await.len(),
        1,
        "the released read appends one snapshot after activation"
    );
    second.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_read_fits_a_budget_shorter_than_the_retry_interval() {
    let dirs = Dirs::new();
    let cwd = dirs.dir("work");
    let held = Held::new(Switches {
        sandbox: true,
        network: false,
        strict: false,
        env: Vec::new(),
    });
    let env = env(
        &dirs,
        Options {
            execution: Some(held.host()),
            platform_env: available_backend_env(&dirs),
            startup_timeout: Some(Duration::from_millis(500)),
            ..Options::default()
        },
    )
    .await;
    let session = env
        .session(&cwd, "")
        .await
        .expect("the session opens inside its shorter opening budget");
    assert_eq!(
        settings_snapshots(&session, "main").await.len(),
        0,
        "the held read appends nothing during the opening"
    );
    held.release();
    until_block(
        &session,
        "<dim-state source=\"dim/settings/execution\">New local commands run in a sandbox. Writable: the workspace, its active worktrees, $TMPDIR and granted paths. Readable: everything except credential stores such as ~/.ssh and ~/.config/gh, unless granted. Network: off",
    )
    .await;
    assert_eq!(
        settings_snapshots(&session, "main").await.len(),
        1,
        "the released read appends one snapshot after activation"
    );
    env.agent.close().await.unwrap();
}

#[cfg(all(unix, not(target_os = "macos")))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_backend_adopts_degraded_execution_state() {
    let dirs = Dirs::new();
    let cwd = dirs.dir("work");
    let execution = Arc::new(Execution(Arc::new(Mutex::new(Switches {
        sandbox: true,
        network: false,
        strict: false,
        env: Vec::new(),
    }))));
    let env = env(
        &dirs,
        Options {
            execution: Some(execution.host()),
            ..Options::default()
        },
    )
    .await;
    let session = env.session(&cwd, "").await.unwrap();
    until_block(
        &session,
        "<dim-state source=\"dim/settings/execution\">New local commands run without a sandbox, with the host user's access: this host has none.",
    )
    .await;
    run(&session, "hello").await;
    let text = request_text(requests(&session).await.last().unwrap());
    assert!(text.contains("New local commands run without a sandbox, with the host user's access: this host has none."), "{text}");
    env.agent.close().await.unwrap();
}
