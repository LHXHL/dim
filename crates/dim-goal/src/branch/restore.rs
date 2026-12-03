use super::*;

impl Owner {
    pub(super) async fn write_guard(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, AgentError> {
        let write = tokio::select! {
            guard = self.write.lock() => guard,
            _ = self.stop.cancelled() => return Err(AgentError::Closed(self.branch_id.clone())),
        };
        self.await_fold().await?;
        self.await_dispatched().await?;
        self.write_status.borrow().clone()?;
        Ok(write)
    }

    /// Waits until the Dispatcher has delivered every fact committed at the
    /// call and returns that cutoff. A decision taken after this wait sees an
    /// input or a turn that committed before it, so the caller does not act on
    /// a stale fold (C4, C5). A caller claiming a decision reads the cutoff
    /// again under its lock: a fact committing while this wait runs leaves the
    /// returned cutoff behind, and the claim catches up to the newer one before
    /// it reads the fold.
    pub(super) async fn await_dispatched(&self) -> Result<u64, AgentError> {
        let through = self.timeline.committed();
        #[cfg(feature = "testing")]
        crate::testing::stage_held(
            &self.session_id,
            &self.branch_id,
            crate::testing::Stage::Cutoff,
            through,
        )
        .await;
        tokio::select! {
            result = self.dispatcher.reached(through) => result.map_err(AgentError::from)?,
            _ = self.stop.cancelled() => return Err(AgentError::Closed("Goal".into())),
        }
        Ok(through)
    }

    /// Releases task admission and takes up what the settlement deferred: a
    /// creation, an interrupt or a fold that reached `settle` while the
    /// decisions were suspended ran no task, and no later input may be needed
    /// for it (Pursuit §4.1, §13 E2).
    pub(super) fn resume_settlement(self: &Arc<Self>) {
        if let Some(interrupt) = self.release_settlement() {
            self.interrupted(interrupt);
        }
        // A change answer the settlement refused states now (R5).
        self.answer_change();
    }

    /// Releases task admission and returns the interrupt the settlement
    /// deferred to the caller: `resume_settlement` takes it up, a caller whose
    /// state write failed leaves it with the fold for a later settlement. That
    /// caller's settlement waited for every task it cancelled to finish before
    /// it wrote, so the decisions it cancelled decide nothing after this
    /// release (Pursuit §4.1, §13 E2, #2119).
    pub(super) fn release_settlement(self: &Arc<Self>) -> Option<u64> {
        let interrupt = {
            let mut state = self.state.lock().unwrap();
            state.terminating = false;
            state.fold.pending_interrupt()
        };
        self.settle();
        interrupt
    }

    pub(super) fn resume_decisions(self: &Arc<Self>) {
        if !self.state.lock().unwrap().fold.running() {
            return;
        }
        let pending = self
            .state
            .lock()
            .unwrap()
            .fold
            .pending_conclusion()
            .is_some();
        if pending {
            self.settle_deferred();
        } else {
            self.decide_end();
        }
        self.settle();
        self.answer_change();
        let owner = self.clone();
        self.tasks.spawn(async move {
            if let Err(error) = owner.drain_deferred().await {
                tracing::warn!(%error, "Goal deferred record could not be stated");
            }
        });
    }
}

impl Owner {}
