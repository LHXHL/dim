pub mod document;
mod runner;
mod sources;

pub(crate) use runner::HooksRuntime;
pub use runner::{HooksBranchPlugin, HooksSessionPlugin};

pub use document::{
    HookEntry, HookEvent, HookGroup, HookHandler, HookState, HooksDocument, OnFailure, entries,
    handlers,
};
pub use sources::{
    HookSourceId, HookSourceSnapshot, HookSourceState, HookSources, HookSourcesError,
    HookSourcesSnapshot, NoHookSources, ReadHookSources, ReadHookSourcesRequest,
};
pub(crate) use sources::{hook_sources_home, read_hook_sources};

#[cfg(feature = "testing")]
pub mod testing {
    use super::runner::HookResult;
    use super::sources::HookSourceId;
    use std::{
        path::{Path, PathBuf},
        sync::Mutex,
    };
    use tokio::sync::oneshot;
    type Watch = (PathBuf, String, oneshot::Sender<String>);
    static WATCHES: Mutex<Vec<Watch>> = Mutex::new(Vec::new());

    pub struct SettledRun {
        settled: oneshot::Receiver<String>,
    }
    impl SettledRun {
        pub async fn settled(&mut self) -> String {
            (&mut self.settled)
                .await
                .unwrap_or_else(|_| "the watch was dropped".into())
        }
    }

    pub fn watch_settled(cwd: &Path, source: &str) -> SettledRun {
        let (settle, settled) = oneshot::channel();
        WATCHES.lock().unwrap().push((
            cwd.canonicalize().expect("an existing working directory"),
            source.to_owned(),
            settle,
        ));
        SettledRun { settled }
    }

    pub(super) fn settle(cwd: &Path, source: &HookSourceId, result: &HookResult) {
        let Ok(cwd) = cwd.canonicalize() else {
            return;
        };
        let source = source.to_string();
        let watch = {
            let mut watches = WATCHES.lock().unwrap();
            let index = watches
                .iter()
                .position(|(watched, held, _)| watched == &cwd && held == &source);
            index.map(|index| watches.swap_remove(index))
        };
        if let Some((_, _, settle)) = watch {
            let status = match result {
                HookResult::Success { .. } => "success".into(),
                HookResult::Blocked { reason } => format!("blocked: {reason}"),
                HookResult::Failed { reason, .. } => reason.clone(),
            };
            let _ = settle.send(status);
        }
    }
}

pub fn install(builder: &mut dim_agent_runtime::AgentBuilder) {
    crate::register_names(builder);
    builder.require_feature(
        dim_agent_runtime::Feature::new("Hooks")
            .session("HooksSession", |names| {
                Ok(Box::new(runner::HooksSessionPlugin::new(names)?))
            })
            .branch("HooksBranch", |names| {
                Ok(Box::new(runner::HooksBranchPlugin::new(names)?))
            }),
    );
}
