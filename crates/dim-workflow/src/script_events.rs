//! Run events on the initiating Session's channel.
//!
//! Every event is published after the archive holds the change it reports, so a
//! reader can always fall back to the record. Sequences are per run and live
//! only in this process: `status` answers the last one it assigned, and a
//! process that has not published an event for a run answers 0, which tells a
//! client to read the snapshot again.
//!
//! Events are notifications for interfaces. They never enter model context, and
//! a Session that is not loaded or not observed simply drops the notice.

use crate::run_archive::{ActivityRecord, ReportState, RunRecord, RunState, StartedBy, now};
use crate::script_engine::{ProgressEvent, RunObserver};
use dim_agent_capabilities::session_broadcast::{self, SessionNotice};
use rutis::Ctx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// The version of the event record.
pub const EVENT_VERSION: u32 = 1;

/// What one event reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventType {
    #[serde(rename = "run.changed")]
    RunChanged,
    #[serde(rename = "activity.changed")]
    ActivityChanged,
    #[serde(rename = "progress.log")]
    ProgressLog,
    #[serde(rename = "progress.phase")]
    ProgressPhase,
    #[serde(rename = "report.changed")]
    ReportChanged,
}

/// One published change of one run.
///
/// `state` is the state of the thing the event is about: the run state for
/// `run.changed` and the progress events, the activity state for
/// `activity.changed` and the report state for `report.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowEvent {
    pub version: u32,
    pub run_id: String,
    /// Strictly increasing per run within this process, from 1.
    pub sequence: u64,
    #[serde(rename = "type")]
    pub kind: EventType,
    pub at: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_index: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Where a published event goes.
pub trait EventSink: Send + Sync {
    /// Delivers one event to the Session that shows the run.
    fn emit(&self, session_id: &str, event: &WorkflowEvent);
}

/// Announces events as Session notices (`source` `workflow`, `kind` `event`)
/// on the owning Session's channel.
pub struct SessionNotices {
    ctx: Ctx,
}

impl SessionNotices {
    pub fn new(ctx: &Ctx) -> Self {
        Self { ctx: ctx.clone() }
    }
}

impl EventSink for SessionNotices {
    fn emit(&self, session_id: &str, event: &WorkflowEvent) {
        let Ok(data) = serde_json::to_value(event) else {
            return;
        };
        session_broadcast::notify(
            &self.ctx,
            session_id,
            SessionNotice {
                source: "workflow".into(),
                kind: "event".into(),
                data,
            },
        );
    }
}

/// The per-run sequences of one process and the sink they reach.
pub struct Events {
    sink: Arc<dyn EventSink>,
    runs: Mutex<BTreeMap<String, Tracked>>,
}

#[derive(Default)]
struct Tracked {
    sequence: u64,
    target: Option<String>,
    report: ReportState,
}

/// The Session that shows one run: the one that started it, else the one its
/// report goes to, which is all a management-started run has.
fn event_target(run: &RunRecord) -> Option<String> {
    match run.started_by {
        StartedBy::Tool => Some(run.caller.session_id.clone()),
        StartedBy::Management => run.report_to.as_ref().map(|to| to.session_id.clone()),
    }
}

impl Events {
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self {
            sink,
            runs: Mutex::new(BTreeMap::new()),
        }
    }

    /// Starts counting events for one executing run and remembers where they
    /// go. A run already tracked keeps its sequence.
    pub fn track(&self, run: &RunRecord) {
        let mut runs = self.runs.lock().expect("workflow events");
        let tracked = runs.entry(run.run_id.clone()).or_default();
        tracked.target = event_target(run);
        tracked.report = run.report.state;
    }

    /// The last sequence this process assigned to `run_id`, or 0.
    pub fn sequence(&self, run_id: &str) -> u64 {
        self.runs
            .lock()
            .expect("workflow events")
            .get(run_id)
            .map_or(0, |tracked| tracked.sequence)
    }

    pub fn run_changed(&self, run: &RunRecord) {
        let draft = Draft {
            preview: Some(run.name.clone()),
            ..Draft::default()
        };
        self.publish(&run.run_id, EventType::RunChanged, run.state.name(), draft);
    }

    pub fn activity_changed(&self, activity: &ActivityRecord) {
        let draft = Draft {
            call_index: Some(activity.call_index),
            attempt: Some(activity.attempt),
            preview: activity.label.clone().or_else(|| activity.phase.clone()),
        };
        self.publish(
            &activity.run_id,
            EventType::ActivityChanged,
            activity.state.name(),
            draft,
        );
    }

    /// Publishes a report-state transition, once per state.
    pub fn report_changed(&self, run: &RunRecord) {
        let (target, event) = {
            let mut runs = self.runs.lock().expect("workflow events");
            let Some(tracked) = runs.get_mut(&run.run_id) else {
                return;
            };
            if tracked.report == run.report.state {
                return;
            }
            tracked.report = run.report.state;
            let Some(target) = tracked.target.clone() else {
                return;
            };
            tracked.sequence += 1;
            let event = assemble(
                &run.run_id,
                tracked.sequence,
                EventType::ReportChanged,
                run.report.state.name(),
                Draft::default(),
            );
            (target, event)
        };
        self.sink.emit(&target, &event);
    }

    fn progress(&self, run_id: &str, event: &ProgressEvent) {
        let (kind, preview) = match event {
            ProgressEvent::Log(message) => (EventType::ProgressLog, message.clone()),
            ProgressEvent::Phase(title) => (EventType::ProgressPhase, title.clone()),
        };
        let draft = Draft {
            preview: Some(preview),
            ..Draft::default()
        };
        self.publish(run_id, kind, RunState::Running.name(), draft);
    }

    fn publish(&self, run_id: &str, kind: EventType, state: &str, draft: Draft) {
        let (target, event) = {
            let mut runs = self.runs.lock().expect("workflow events");
            let Some(tracked) = runs.get_mut(run_id) else {
                return;
            };
            let Some(target) = tracked.target.clone() else {
                return;
            };
            tracked.sequence += 1;
            (
                target,
                assemble(run_id, tracked.sequence, kind, state, draft),
            )
        };
        self.sink.emit(&target, &event);
    }
}

#[derive(Default)]
struct Draft {
    call_index: Option<u32>,
    attempt: Option<u32>,
    preview: Option<String>,
}

fn assemble(
    run_id: &str,
    sequence: u64,
    kind: EventType,
    state: &str,
    draft: Draft,
) -> WorkflowEvent {
    WorkflowEvent {
        version: EVENT_VERSION,
        run_id: run_id.to_string(),
        sequence,
        kind,
        at: now(),
        state: state.to_string(),
        call_index: draft.call_index,
        attempt: draft.attempt,
        preview: draft.preview,
    }
}

impl RunObserver for Events {
    fn activity(&self, activity: &ActivityRecord) {
        self.activity_changed(activity);
    }

    fn progress(&self, run_id: &str, event: &ProgressEvent) {
        Events::progress(self, run_id, event);
    }

    fn run_changed(&self, run: &RunRecord) {
        Events::run_changed(self, run);
        self.report_changed(run);
    }
}
