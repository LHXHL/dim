use crate::run_archive::{ActivityRecord, ReportState, RunRecord, RunState, StartedBy, now};
use crate::script_engine::{ProgressEvent, RunObserver};
use dim_agent_capabilities::host::session_broadcast::{self, SessionNotice};
use rutis::Ctx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub const EVENT_VERSION: u32 = 1;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowEvent {
    pub version: u32,
    pub run_id: String,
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

pub trait EventSink: Send + Sync {
    fn emit(&self, session_id: &str, event: &WorkflowEvent);
}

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

    pub fn track(&self, run: &RunRecord) {
        let mut runs = self.runs.lock().expect("workflow events");
        let tracked = runs.entry(run.run_id.clone()).or_default();
        tracked.target = event_target(run);
        tracked.report = run.report.state;
    }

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
