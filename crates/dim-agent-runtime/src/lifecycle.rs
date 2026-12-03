use crate::{AgentError, Result};
use futures_util::FutureExt;
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::watch;

/// Memoizes one owned close task. Cancelling a waiter never cancels cleanup.
#[derive(Default)]
pub(crate) struct CloseOnce<T = ()> {
    started: AtomicBool,
    result: watch::Sender<Option<Result<T>>>,
}
impl<T: Clone + Send + Sync + 'static> CloseOnce<T> {
    pub fn finished(&self) -> bool {
        self.result.borrow().is_some()
    }
    pub fn started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }
    pub fn start(
        &self,
        handle: &tokio::runtime::Handle,
        work: impl Future<Output = Result<T>> + Send + 'static,
    ) -> rutis::host::BoxFuture<'static, Result<T>> {
        if !self.started.swap(true, Ordering::AcqRel) {
            let send = self.result.clone();
            handle.spawn(async move {
                let result = AssertUnwindSafe(work)
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| Err(AgentError::fault("close", "cleanup task panicked")));
                send.send_replace(Some(result));
            });
        }
        self.wait()
    }
    pub fn wait(&self) -> rutis::host::BoxFuture<'static, Result<T>> {
        let mut result = self.result.subscribe();
        Box::pin(async move {
            loop {
                if let Some(done) = result.borrow().clone() {
                    return done;
                }
                result
                    .changed()
                    .await
                    .map_err(|_| AgentError::fault("close", "close result channel ended"))?;
            }
        })
    }
}
/// Reason recorded for work a capability reload left unfinished.
pub const CAPABILITY_RELOADING: &str = "capability reloading";

#[derive(Clone, Default)]
pub struct FaultReporter(Arc<Faults>);
/// The fault this reporter holds. `report` takes `current` and then the
/// channel's lock to publish the same value; no path takes them in the other
/// order while holding a read of the channel.
#[derive(Default)]
struct Faults {
    current: Mutex<Option<AgentError>>,
    changed: watch::Sender<Option<AgentError>>,
}
impl FaultReporter {
    pub fn report(&self, error: AgentError) {
        let mut current = self.0.current.lock().unwrap();
        let taken = match &*current {
            None => true,
            Some(held) => error.is_storage() && !held.is_storage(),
        };
        if !taken {
            return;
        }
        *current = Some(error);
        self.0.changed.send_replace(current.clone());
    }
    pub fn watch(&self) -> watch::Receiver<Option<AgentError>> {
        self.0.changed.subscribe()
    }
    pub fn failure(&self) -> Option<AgentError> {
        self.0.current.lock().unwrap().clone()
    }
    /// Holds what this reporter records, so a report either completed before
    /// this returns or waits for the guard to drop. A publication decision
    /// reads the fault and publishes under the guard: a report ordered before
    /// the decision is a startup failure, one ordered after it is a fault of
    /// the published Session (#1955).
    pub(crate) fn hold(&self) -> HeldFaults<'_> {
        HeldFaults(self.0.current.lock().unwrap())
    }
}
pub(crate) struct HeldFaults<'a>(MutexGuard<'a, Option<AgentError>>);
impl HeldFaults<'_> {
    pub(crate) fn failure(&self) -> Option<&AgentError> {
        self.0.as_ref()
    }
}

pub(crate) async fn guarded<T>(
    component: &'static str,
    work: impl Future<Output = Result<T>> + Send,
) -> Result<T> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(AgentError::fault(component, "operation panicked")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread, time::Duration};

    /// A report that has not landed when the decision starts waits for it: the
    /// decision reads no fault and publishes, and the report is ordered after
    /// it, as a fault of the published Session (#1955).
    #[test]
    fn a_report_waits_for_the_decision_that_reads_the_faults() {
        let faults = FaultReporter::default();
        let held = faults.hold();
        assert!(held.failure().is_none());
        let changed = faults.watch();
        let (started, arriving) = mpsc::channel();
        let reporter = faults.clone();
        let report = thread::spawn(move || {
            started.send(()).unwrap();
            reporter.report(AgentError::fault("probe", "reported during the decision"));
        });
        arriving.recv().unwrap();
        thread::sleep(Duration::from_millis(50));
        assert!(
            changed.borrow().is_none(),
            "a report landed while the decision held the faults"
        );
        drop(held);
        report.join().unwrap();
        assert!(matches!(faults.failure(), Some(AgentError::Fault { .. })));
    }

    /// A report ordered before the decision is what the decision reads, with
    /// the reporter's precedence kept.
    #[test]
    fn the_decision_reads_a_report_that_completed_first() {
        let faults = FaultReporter::default();
        faults.report(AgentError::fault("probe", "first"));
        faults.report(AgentError::Storage("store failed".into()));
        assert!(matches!(
            faults.hold().failure(),
            Some(AgentError::Storage(_))
        ));
        faults.report(AgentError::fault("probe", "later"));
        assert!(
            matches!(faults.hold().failure(), Some(AgentError::Storage(_))),
            "the storage fault stays the winner"
        );
    }
}
