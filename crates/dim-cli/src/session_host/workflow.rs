//! Workflow runs of the displayed Session: one status read at a time, live
//! `session.notice` events for the runs this Session owns, and the panel's
//! control requests, through the advertised `workflow.*` management methods.

use std::collections::{BTreeMap, HashSet};

use super::*;
use crate::model::view::WorkflowAction;
use crate::wire::{
    WorkflowEvent, WorkflowEventKind, WorkflowRecent, WorkflowRun, WorkflowState, WorkflowStatus,
    workflow_report, workflow_tool_run,
};

/// The least time between automatic reads of known unfinished runs.
const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct WorkflowReads {
    /// `workflow` tool calls whose results can name a run.
    calls: HashSet<(String, String, String)>,
    /// Runs the Session owns, in rotation order.
    known: BTreeMap<String, Known>,
    /// The run the last automatic read named.
    last: Option<String>,
    /// An explicit discovery waits for the read slot.
    discovery: bool,
    pub request: Option<StatusRead>,
    /// When the next automatic read may go out.
    pub next_at: Option<tokio::time::Instant>,
    /// Automatic reads stop after a failure until the panel reopens.
    error: Option<String>,
    /// The panel has displayed that failure; the next open retries it.
    error_shown: bool,
    observed: bool,
    pub controls: Vec<WorkflowControl>,
}

struct Known {
    /// The line the run's row belongs to.
    branch_id: String,
    /// The last event sequence already shown for this run.
    applied: u64,
    /// The read after a fact reported the run's end went out.
    settled: bool,
    /// The owner no longer returns the run.
    unavailable: bool,
}

pub(super) struct StatusRead {
    pub id: u64,
    projection_id: u64,
    /// The run this read refreshes; `None` is the Session's recent-runs read.
    run_id: Option<String>,
    /// A control reply settled after this read was sent.
    stale: bool,
}

pub(super) struct WorkflowControl {
    pub id: u64,
    run_id: String,
    action: WorkflowAction,
    projection_id: u64,
}

impl WorkflowReads {
    pub fn inventory(&self, supported: bool) -> WorkflowInventory {
        if !supported {
            WorkflowInventory::Absent
        } else if let Some(error) = &self.error {
            WorkflowInventory::Failed {
                error: error.clone(),
                observed: self.observed,
            }
        } else {
            WorkflowInventory::Ready
        }
    }

    /// A new run asks for a read, unless a failure stopped automatic reads
    /// until the panel reopens.
    pub fn schedule(&mut self) {
        if self.error.is_none() {
            self.next_at.get_or_insert_with(tokio::time::Instant::now);
        }
    }

    /// A failed read stops automatic reads; no wake stays scheduled.
    pub fn fail(&mut self, error: String) {
        self.error = Some(error);
        self.error_shown = false;
        self.next_at = None;
    }

    /// A fresh attachment knows no runs; an outstanding read keeps its slot.
    pub fn clear(&mut self) {
        *self = Self {
            request: self.request.take(),
            controls: std::mem::take(&mut self.controls),
            ..Self::default()
        };
    }

    /// The run `run_id` with the line it belongs to.
    fn adopt(&mut self, run_id: &str, branch_id: &str, applied: u64) -> &mut Known {
        let known = self.known.entry(run_id.to_owned()).or_insert(Known {
            branch_id: branch_id.to_owned(),
            applied: 0,
            settled: false,
            unavailable: false,
        });
        known.branch_id = branch_id.to_owned();
        known.applied = known.applied.max(applied);
        known
    }
}

impl Worker {
    fn workflow_supported(&self) -> bool {
        self.client.supports(&["workflow.status"])
    }

    /// A status read may start now: the connection advertises the method, the
    /// Session is attached, no read is in flight and no failure stopped reads.
    pub(super) fn workflow_ready(&self) -> bool {
        self.workflow_supported()
            && !self.session_id.is_empty()
            && self.workflow.request.is_none()
            && (self.workflow.error.is_none() || self.workflow.discovery)
    }

    /// Finds run IDs in the producer-defined fields of tool results and
    /// report inputs, never in result prose. Each is a run of this Session.
    pub(super) fn discover_workflow(&mut self, branch_id: &str, event: &Event) {
        let mut observed = Vec::new();
        match &event.content {
            EventContent::ToolCall(data) => {
                for call in data.calls.iter().filter(|call| call.name == "workflow") {
                    self.workflow.calls.insert((
                        branch_id.to_owned(),
                        data.request_id.clone(),
                        call.id.clone(),
                    ));
                }
            }
            EventContent::ToolCompleted(data) => {
                if self.workflow.calls.remove(&(
                    branch_id.to_owned(),
                    data.request_id.clone(),
                    data.call_id.clone(),
                )) {
                    observed.extend(workflow_tool_run(&data.result));
                }
            }
            EventContent::ToolResult(data) => {
                for result in &data.results {
                    if self.workflow.calls.remove(&(
                        branch_id.to_owned(),
                        data.request_id.clone(),
                        result.call_id.clone(),
                    )) {
                        observed.extend(workflow_tool_run(&result.result));
                    }
                }
            }
            EventContent::Input(data) => {
                for block in &data.blocks {
                    let dim_agent_types::InputBlock::Raw { text, .. } = block;
                    observed.extend(workflow_report(text));
                }
            }
            _ => {}
        }
        for (run_id, state) in observed {
            self.workflow.adopt(&run_id, branch_id, 0);
            if !state.unfinished() {
                self.workflow.schedule();
            }
        }
        if !self.workflow.known.is_empty() {
            self.workflow.schedule();
        }
    }

    /// Reads a known run while the owner may still change it: an unfinished
    /// one, or once more after a fact reported its end.
    fn workflow_refreshes(&self, run_id: &str, known: &Known) -> bool {
        if known.unavailable {
            return false;
        }
        let record = self.projection.workflow(run_id);
        match record {
            Some(view) if view.run.state.unfinished() => true,
            Some(_) => !known.settled,
            None => true,
        }
    }

    /// Reopening the panel reads every known run again and resumes reads a
    /// failure stopped.
    ///
    /// The first open after a failure keeps showing it; the retry it schedules
    /// may refresh a row, and the next open clears the failure and resumes
    /// automatic reads.
    pub(super) fn discover_workflows(&mut self) {
        if self.workflow_supported() {
            for known in self.workflow.known.values_mut() {
                known.settled = false;
                known.unavailable = false;
            }
            if self.workflow.error_shown {
                self.workflow.error = None;
            } else if self.workflow.error.is_some() {
                self.workflow.error_shown = true;
            }
            self.workflow.discovery = true;
            self.workflow.schedule();
            self.changed();
        }
    }

    /// Reads the runs this Session owns before refreshing the details of the
    /// ones already known.
    async fn discover_workflow_runs(&mut self) {
        self.workflow.discovery = false;
        self.workflow.next_at = None;
        match self
            .client
            .send("workflow.status", json!({"session_id": self.session_id}))
            .await
        {
            Ok(id) => {
                self.workflow.request = Some(StatusRead {
                    id,
                    projection_id: self.projection_id,
                    run_id: None,
                    stale: false,
                });
            }
            Err(error) => self.workflow.fail(error.to_string()),
        }
        self.changed();
    }

    pub(super) async fn poll_workflow(&mut self) {
        if !self.workflow_ready() {
            // A read in flight is a busy slot, not a stopped reader: it frees
            // the slot itself, and the timer shares this eligibility check, so
            // the busy slot cannot spin it.
            if self.workflow.request.is_none() {
                self.workflow.next_at = None;
            }
            return;
        }
        if !self.workflow.discovery
            && self
                .workflow
                .next_at
                .is_none_or(|at| at > tokio::time::Instant::now())
        {
            return;
        }
        if self.workflow.discovery {
            self.discover_workflow_runs().await;
            return;
        }
        self.workflow.next_at = None;
        let last = self.workflow.last.clone().unwrap_or_default();
        let refreshes = |(id, known): &(&String, &Known)| self.workflow_refreshes(id, known);
        let next = self
            .workflow
            .known
            .iter()
            .filter(|(id, _)| **id > last)
            .find(refreshes)
            .or_else(|| self.workflow.known.iter().find(refreshes))
            .map(|(id, _)| id.clone());
        let Some(id) = next else { return };
        let known = self.workflow.known.get_mut(&id).expect("known run");
        known.settled = !self
            .projection
            .workflow(&id)
            .is_none_or(|view| view.run.state.unfinished());
        self.workflow.last = Some(id.clone());
        match self
            .client
            .send("workflow.status", json!({"run_id": id}))
            .await
        {
            Ok(request_id) => {
                self.workflow.request = Some(StatusRead {
                    id: request_id,
                    projection_id: self.projection_id,
                    run_id: Some(id),
                    stale: false,
                });
            }
            Err(error) => self.workflow.fail(error.to_string()),
        }
        self.changed();
    }

    pub(super) fn workflow_reply(&mut self, result: Result<serde_json::Value, client::RpcError>) {
        let request = self.workflow.request.take().expect("matched status read");
        if request.projection_id != self.projection_id {
            return;
        }
        if request.stale {
            self.workflow.next_at = Some(if request.run_id.is_some() {
                tokio::time::Instant::now() + REFRESH_INTERVAL
            } else {
                tokio::time::Instant::now()
            });
            self.changed();
            return;
        }
        let Some(run_id) = request.run_id else {
            self.workflow_recent(result);
            return;
        };
        self.workflow.next_at = Some(tokio::time::Instant::now() + REFRESH_INTERVAL);
        self.changed();
        match result {
            Err(error) if app_error(&error) == Some("run_not_found") => {
                if let Some(known) = self.workflow.known.get_mut(&run_id) {
                    known.unavailable = true;
                }
                self.projection.workflow_unavailable(&run_id);
            }
            Err(error) => self.workflow.fail(error.to_string()),
            Ok(value) => match serde_json::from_value::<WorkflowStatus>(value) {
                Ok(status) if status.run.run_id == run_id => {
                    let known = self.workflow.known.get(&run_id);
                    if known.is_some_and(|known| status.run.event_sequence < known.applied) {
                        return;
                    }
                    let branch_id = known.map_or_else(
                        || self.default_branch.clone(),
                        |known| known.branch_id.clone(),
                    );
                    // A retry refreshes a row while the failure stays shown;
                    // only a read without a pending failure observes it.
                    if self.workflow.error.is_none() {
                        self.workflow.observed = true;
                    }
                    self.workflow
                        .adopt(&run_id, &branch_id, status.run.event_sequence);
                    self.projection.set_workflow(&branch_id, status);
                }
                _ => self
                    .workflow
                    .fail("Invalid workflow.status response".into()),
            },
        }
    }

    /// Adopts the Session's recent runs and lets the next poll refresh their
    /// details. The runs the panel already knew keep their line.
    fn workflow_recent(&mut self, result: Result<serde_json::Value, client::RpcError>) {
        match result {
            Err(error) => self.workflow.fail(error.to_string()),
            Ok(value) => match serde_json::from_value::<WorkflowRecent>(value) {
                Ok(recent) => {
                    if self.workflow.error.is_none() {
                        self.workflow.observed = true;
                    }
                    for run in recent.runs {
                        let known = self.workflow.known.get(&run.run_id);
                        if known.is_some_and(|known| run.event_sequence < known.applied) {
                            continue;
                        }
                        let branch_id = known.map_or_else(
                            || self.default_branch.clone(),
                            |known| known.branch_id.clone(),
                        );
                        self.workflow
                            .adopt(&run.run_id, &branch_id, run.event_sequence);
                        self.projection.apply_workflow_run(&branch_id, run);
                    }
                    self.workflow.next_at = Some(tokio::time::Instant::now());
                }
                Err(_) => self
                    .workflow
                    .fail("Invalid workflow.status response".into()),
            },
        }
        self.changed();
    }

    /// Applies one live notice of a run this Session owns. The notice is not
    /// authoritative: a sequence at or below the last applied one is already
    /// in the row, and the next status read repairs anything else.
    pub(super) fn workflow_notice(&mut self, data: &serde_json::Value) {
        let Ok(event) = serde_json::from_value::<WorkflowEvent>(data.clone()) else {
            return;
        };
        if !self.workflow.known.contains_key(&event.run_id) {
            // Only a run this Session started or receives a report from is
            // published here, so the notice itself associates it.
            let branch_id = self.default_branch.clone();
            self.workflow.adopt(&event.run_id, &branch_id, 0);
            self.workflow.schedule();
        }
        let known = self
            .workflow
            .known
            .get_mut(&event.run_id)
            .expect("adopted run");
        if event.sequence <= known.applied {
            return;
        }
        known.applied = event.sequence;
        let ended = matches!(event.kind, WorkflowEventKind::RunChanged)
            && WorkflowState::from_name(&event.state).is_some_and(|state| !state.unfinished());
        if ended {
            known.settled = false;
        }
        self.projection.workflow_event(&event);
        if ended {
            self.workflow.schedule();
        }
        self.changed();
    }

    /// One control request from the panel. The owner settles the run; the
    /// row shows the request until a reply or an event reports the state.
    pub(super) async fn control_workflow(
        &mut self,
        session_id: String,
        projection_id: u64,
        run_id: String,
        action: WorkflowAction,
    ) {
        if session_id != self.session_id || projection_id != self.projection_id {
            self.send(Update::Notice(
                "Task attachment changed; reopen the panel before controlling work".into(),
            ));
            return;
        }
        if !self.client.supports(&["workflow.control"]) {
            self.send(Update::Notice("Workflow control unavailable".into()));
            return;
        }
        let allows = |state: WorkflowState| match action {
            WorkflowAction::Pause => state == WorkflowState::Running,
            WorkflowAction::Resume => state == WorkflowState::Paused,
            WorkflowAction::Stop => state.unfinished(),
        };
        let ready = self
            .projection
            .workflow(&run_id)
            .is_some_and(|view| view.pending.is_none() && allows(view.run.state));
        if !ready {
            return;
        }
        match self
            .client
            .send(
                "workflow.control",
                json!({"run_id": run_id, "action": action.name()}),
            )
            .await
        {
            Ok(id) => {
                self.projection
                    .workflow_control_pending(&run_id, Some(action));
                self.workflow.controls.push(WorkflowControl {
                    id,
                    run_id,
                    action,
                    projection_id,
                });
            }
            Err(error) => self.send(Update::Notice(format!(
                "Workflow {} {run_id}: {error}",
                action.name()
            ))),
        }
        self.changed();
    }

    pub(super) fn workflow_control_reply(
        &mut self,
        index: usize,
        result: Result<serde_json::Value, client::RpcError>,
    ) {
        let control = self.workflow.controls.remove(index);
        if control.projection_id != self.projection_id {
            return;
        }
        if let Err(error) = self.workflow_controlled(&control.run_id, control.action, result) {
            self.send(Update::Notice(format!(
                "Workflow {} {}: {error}",
                control.action.name(),
                control.run_id
            )));
        }
    }

    /// Adopts a control reply's stored run over any read sent before it.
    pub(super) fn workflow_controlled(
        &mut self,
        run_id: &str,
        action: WorkflowAction,
        result: Result<serde_json::Value, client::RpcError>,
    ) -> Result<(), String> {
        self.projection.workflow_control_pending(run_id, None);
        self.changed();
        let value = result.map_err(|error| error.to_string())?;
        let run = serde_json::from_value::<WorkflowRun>(value)
            .ok()
            .filter(|run| run.run_id == run_id)
            .ok_or_else(|| format!("Invalid workflow.control ({}) response", action.name()))?;
        if let Some(request) = &mut self.workflow.request {
            request.stale = true;
        }
        let branch_id = self.workflow.known.get(run_id).map_or_else(
            || self.default_branch.clone(),
            |known| known.branch_id.clone(),
        );
        if let Some(known) = self.workflow.known.get_mut(run_id) {
            known.applied = known.applied.max(run.event_sequence);
            known.settled = false;
        }
        self.projection.apply_workflow_run(&branch_id, run);
        Ok(())
    }

    /// Stop-all cannot describe Workflow runs while their inventory is
    /// failed.
    pub(super) fn workflow_incomplete(&self) -> bool {
        matches!(
            self.workflow.inventory(self.workflow_supported()),
            WorkflowInventory::Failed { .. }
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::client::Message;

    fn step(sequence: u64, name: &str, data: serde_json::Value) -> Event {
        serde_json::from_value(json!({
            "id": format!("{name}-{sequence}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "step",
            "name": name,
            "data": data,
        }))
        .expect("a step event")
    }

    fn call(sequence: u64, id: &str) -> Event {
        step(
            sequence,
            "tool-call",
            json!({
                "turn_id": "turn",
                "request_id": "request",
                "calls": [{"id": id, "name": "workflow", "input": {"action": "start", "name": "nightly-check"}}],
            }),
        )
    }

    fn completed(sequence: u64, id: &str, run_id: &str) -> Event {
        step(
            sequence,
            "tool-completed",
            json!({
                "turn_id": "turn",
                "request_id": "request",
                "call_id": id,
                "call_event_id": format!("{id}-use"),
                "result": {
                    "content": format!("workflow \"nightly-check\" started: {run_id}"),
                    "structuredContent": {"run_id": run_id, "name": "nightly-check", "state": "running"},
                },
            }),
        )
    }

    /// One status reply of `run_id` in `state`.
    fn status(run_id: &str, state: &str, event_sequence: u64) -> serde_json::Value {
        json!({
            "run": {
                "run_id": run_id,
                "name": "nightly-check",
                "state": state,
                "cwd": "/work",
                "created_at": "2026-10-26T10:00:00.000Z",
                "updated_at": "2026-10-26T10:01:00.000Z",
                "ended_at": if state == "running" { serde_json::Value::Null } else { json!("2026-10-26T10:02:00.000Z") },
                "event_sequence": event_sequence,
                "report": {"state": "none"},
                "result": null,
                "error": null,
            },
            "activities": {
                "items": [{
                    "call_index": 0,
                    "attempt": 0,
                    "label": "review:a",
                    "phase": "Review",
                    "state": "running",
                    "session_id": "stage",
                    "output_preview": "",
                    "output_truncated": false,
                    "error": null,
                    "started_at": "2026-10-26T10:00:01.000Z",
                    "ended_at": null,
                }],
                "next_cursor": null,
                "total": 1,
                "truncated": false,
            },
        })
    }

    /// One run as the recent-runs form returns it: a summary without a page.
    fn run_summary(run_id: &str, state: &str, event_sequence: u64) -> serde_json::Value {
        status(run_id, state, event_sequence)["run"].clone()
    }

    /// Answers the outstanding status read with `result`.
    async fn reply(worker: &mut Worker, result: Result<serde_json::Value, client::RpcError>) {
        let id = worker
            .workflow
            .request
            .as_ref()
            .expect("a status read in flight")
            .id;
        worker
            .message(Message::Response { id, result })
            .await
            .unwrap();
    }

    async fn worker_with_status() -> Worker {
        let mut features = crate::session_host::TEST_FEATURES.to_vec();
        features.push("workflow.status");
        features.push("workflow.control");
        let (mut worker, _receiver, _sent) = crate::session_host::test_worker(&features).await;
        worker.session_id = "s1".into();
        worker
    }

    /// A failed status read stops automatic reads: it keeps no wake for the
    /// Session loop, a run fact that arrives while they are stopped does not
    /// schedule one, and reopening the panel reads again. An RPC failure and
    /// a run record that does not decode end the same way; a successful reply
    /// schedules the next read.
    #[tokio::test]
    async fn a_failed_workflow_read_keeps_no_wake_for_the_next_read() {
        let mut worker = worker_with_status().await;
        worker.discover_workflow("main", &call(1, "wf-call"));
        worker.discover_workflow("main", &completed(2, "wf-call", "run-a"));
        assert!(
            worker.workflow.next_at.is_some(),
            "the run fact asks for a status read"
        );

        worker.poll_workflow().await;
        reply(
            &mut worker,
            Err(client::RpcError {
                code: -32000,
                message: "store busy".into(),
                data: Some(json!({"appError": "service_unavailable"})),
            }),
        )
        .await;
        assert!(worker.workflow.error.is_some(), "the failure is recorded");
        assert!(
            worker.workflow.next_at.is_none(),
            "a failed read leaves no automatic read wake"
        );

        worker.discover_workflow("main", &call(3, "wf-call-2"));
        worker.discover_workflow("main", &completed(4, "wf-call-2", "run-b"));
        assert!(
            worker.workflow.next_at.is_none(),
            "a stopped reader schedules no read"
        );
        worker.poll_workflow().await;
        assert!(
            worker.workflow.request.is_none(),
            "a stopped reader sends no read"
        );

        worker.discover_workflows();
        assert!(
            worker.workflow.error.is_some(),
            "the first open keeps showing the failure"
        );
        worker.poll_workflow().await;
        assert!(
            worker.workflow.request.is_some(),
            "the first open retries the read"
        );
        reply(&mut worker, Ok(json!({"not": "a status"}))).await;
        assert!(
            worker.workflow.next_at.is_none(),
            "a reply that is not a status leaves no wake"
        );

        worker.discover_workflows();
        worker.poll_workflow().await;
        assert!(
            worker
                .workflow
                .request
                .as_ref()
                .expect("the retry's inventory")
                .run_id
                .is_none(),
            "an open reads the Session's runs before the known details"
        );
        reply(
            &mut worker,
            Ok(json!({"runs": [run_summary("run-a", "running", 0)]})),
        )
        .await;
        assert!(
            worker.projection.workflow("run-a").is_some(),
            "the retry's run is shown"
        );
        assert!(
            worker.workflow.error.is_some() && !worker.workflow.observed,
            "a retry refreshes the row but does not observe the inventory"
        );
        assert!(worker.workflow.error_shown, "the failure was shown");

        worker.discover_workflows();
        assert!(
            worker.workflow.error.is_none(),
            "the next open clears the failure"
        );
        worker.poll_workflow().await;
        reply(
            &mut worker,
            Ok(json!({"runs": [run_summary("run-a", "running", 0)]})),
        )
        .await;
        assert!(
            worker.workflow.observed,
            "a read without a failure observes the inventory"
        );
        worker.poll_workflow().await;
        let id = worker
            .workflow
            .request
            .as_ref()
            .expect("the read after the inventory")
            .run_id
            .clone()
            .expect("a known run's details");
        reply(&mut worker, Ok(status(&id, "running", 0))).await;
        assert!(
            worker.workflow.next_at.is_some(),
            "a successful reply schedules the next read"
        );
    }

    /// A replayed run fact asks for a status read even when the connection
    /// does not advertise `workflow.status`; no read follows, so the poll
    /// drops the deadline instead of leaving the Session loop an expired one.
    #[tokio::test]
    async fn a_replayed_run_fact_without_the_workflow_method_keeps_no_wake() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        assert!(
            !worker.client.supports(&["workflow.status"]),
            "the test daemon advertises no workflow status"
        );
        worker.session_id = "s1".into();
        worker.replay("main", call(1, "wf-call"));
        worker.replay("main", completed(2, "wf-call", "run-a"));
        assert!(
            worker.workflow.next_at.is_some(),
            "the replayed run fact asks for a status read"
        );

        worker.poll_workflow().await;
        assert!(
            worker.workflow.request.is_none(),
            "a connection without workflow.status sends no read"
        );
        assert!(
            worker.workflow.next_at.is_none(),
            "a connection without workflow.status leaves no wake armed"
        );
    }

    /// A live notice at or below the sequence its status read carried is
    /// already shown; a newer one moves the row, and a notice that names a run
    /// no fact did associates it with this Session and asks for a read.
    #[tokio::test]
    async fn a_notice_moves_rows_only_past_the_snapshot_sequence() {
        let mut worker = worker_with_status().await;
        worker.discover_workflow("main", &call(1, "wf-call"));
        worker.discover_workflow("main", &completed(2, "wf-call", "run-a"));
        worker.poll_workflow().await;
        reply(&mut worker, Ok(status("run-a", "running", 4))).await;
        assert_eq!(
            worker
                .projection
                .workflow("run-a")
                .map(|view| view.run.event_sequence),
            Some(4)
        );

        worker.workflow_notice(&json!({
            "version": 1, "run_id": "run-a", "sequence": 4, "type": "run.changed",
            "at": "2026-10-26T10:03:00.000Z", "state": "paused",
        }));
        assert_eq!(
            worker
                .projection
                .workflow("run-a")
                .map(|view| view.run.state),
            Some(WorkflowState::Running),
            "a notice the snapshot already covers changes nothing"
        );

        worker.workflow_notice(&json!({
            "version": 1, "run_id": "run-a", "sequence": 5, "type": "run.changed",
            "at": "2026-10-26T10:03:00.000Z", "state": "paused",
        }));
        assert_eq!(
            worker
                .projection
                .workflow("run-a")
                .map(|view| view.run.state),
            Some(WorkflowState::Paused),
            "a newer notice moves the row"
        );

        assert!(!worker.workflow.known.contains_key("run-report"));
        worker.workflow_notice(&json!({
            "version": 1, "run_id": "run-report", "sequence": 1, "type": "report.changed",
            "at": "2026-10-26T10:03:00.000Z", "state": "delivered",
        }));
        assert!(
            worker.workflow.known.contains_key("run-report"),
            "a notice associates the run this Session owns"
        );
        assert!(
            worker.workflow.next_at.is_some(),
            "the newly associated run asks for a status read"
        );
    }

    /// A live notice advances a run past the last status read; a recent-runs
    /// reply sent before that notice must not move the row or the applied
    /// sequence back to what it knew.
    #[tokio::test]
    async fn a_stale_recent_reply_does_not_rewind_a_row_a_notice_advanced() {
        let mut worker = worker_with_status().await;
        worker.discover_workflow("main", &call(1, "wf-call"));
        worker.discover_workflow("main", &completed(2, "wf-call", "run-a"));
        worker.poll_workflow().await;
        reply(&mut worker, Ok(status("run-a", "running", 4))).await;
        assert_eq!(
            worker
                .workflow
                .known
                .get("run-a")
                .map(|known| known.applied),
            Some(4)
        );

        worker.workflow_notice(&json!({
            "version": 1, "run_id": "run-a", "sequence": 8, "type": "run.changed",
            "at": "2026-10-26T10:03:00.000Z", "state": "paused",
        }));
        let advanced = worker
            .projection
            .workflow("run-a")
            .expect("the row stays")
            .run
            .event_sequence;
        assert_eq!(advanced, 8, "the notice is shown");

        worker.discover_workflows();
        worker.poll_workflow().await;
        reply(
            &mut worker,
            Ok(json!({"runs": [run_summary("run-a", "running", 4)]})),
        )
        .await;

        let row = worker.projection.workflow("run-a").expect("the row stays");
        assert_eq!(
            row.run.state,
            WorkflowState::Paused,
            "the reply the notice already covered does not move the row"
        );
        assert_eq!(row.run.event_sequence, 8, "the row keeps its sequence");
        assert_eq!(
            worker
                .workflow
                .known
                .get("run-a")
                .map(|known| known.applied),
            Some(8),
            "the applied sequence never goes backwards"
        );
    }

    /// A control request is refused for a state the run is not in, and its
    /// reply adopts the stored run over a read sent before it.
    #[tokio::test]
    async fn a_control_reply_settles_the_row_and_the_older_read_is_dropped() {
        let mut worker = worker_with_status().await;
        worker.discover_workflow("main", &call(1, "wf-call"));
        worker.discover_workflow("main", &completed(2, "wf-call", "run-a"));
        worker.poll_workflow().await;
        reply(&mut worker, Ok(status("run-a", "running", 4))).await;

        worker.workflow.next_at = Some(tokio::time::Instant::now());
        worker.poll_workflow().await;
        let read = worker
            .workflow
            .request
            .as_ref()
            .expect("the next read is in flight")
            .id;

        worker
            .control_workflow(
                "s1".into(),
                worker.projection_id,
                "run-a".into(),
                WorkflowAction::Pause,
            )
            .await;
        let control = worker
            .workflow
            .controls
            .first()
            .expect("the control request is in flight")
            .id;
        assert!(
            worker
                .projection
                .workflow("run-a")
                .is_some_and(|view| view.pending == Some(WorkflowAction::Pause)),
            "the row shows the request"
        );
        let paused = status("run-a", "paused", 6);
        worker
            .message(Message::Response {
                id: control,
                result: Ok(paused["run"].clone()),
            })
            .await
            .unwrap();
        let row = worker.projection.workflow("run-a").expect("the row stays");
        assert!(
            row.pending.is_none() && row.run.state == WorkflowState::Paused,
            "the reply settles the row: {row:?}"
        );
        assert_eq!(
            row.activities.len(),
            1,
            "a summary-only reply keeps the activities the row had"
        );

        worker
            .message(Message::Response {
                id: read,
                result: Ok(status("run-a", "running", 2)),
            })
            .await
            .unwrap();
        assert_eq!(
            worker
                .projection
                .workflow("run-a")
                .map(|view| view.run.state),
            Some(WorkflowState::Paused),
            "a read sent before the control reply does not rewind the row"
        );
    }
}
