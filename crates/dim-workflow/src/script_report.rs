//! Report delivery and its retry queue.
//!
//! A run that ends `completed` or `failed` reports its final result as one
//! Steer input to the run's report target. The terminal write stamps
//! `report.state = pending` and the stable submission id, so a retried
//! delivery is deduplicated by the Session input queue. A status read never
//! triggers delivery: the owner's timer retries on the contract's backoff and
//! the startup scan picks up whatever a previous process left pending.

use crate::run_archive::{
    ArchiveError, ReportRecord, ReportState, RunArchive, RunRecord, RunState, now,
};
use crate::script_engine::{RunObserver, RunOutcome};
use crate::script_owner::Shared;
use crate::script_stage::deliver as deliver_input;
use dim_agent_types::markup::escaped;
use dim_agent_types::{InputBlock, InputMessageData, InputMode};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// The final-result preview a report carries.
pub const REPORT_PREVIEW_BYTES: usize = 4 * 1024;
/// How many activity states a report lists before it summarizes the rest.
pub const REPORT_ACTIVITY_LINES: usize = 20;
/// The retry delays of one undelivered report, in seconds; the last one
/// repeats.
const BACKOFF_SECONDS: [u64; 6] = [5, 15, 60, 300, 900, 1800];

/// How one delivery attempt ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    Undeliverable,
    Retry,
}

/// The pending reports of this process and when each is next due.
pub struct Reports {
    pending: Mutex<BTreeMap<String, Attempt>>,
    notify: Notify,
}

struct Attempt {
    tries: u32,
    due: Instant,
}

impl Default for Reports {
    fn default() -> Self {
        Self {
            pending: Mutex::new(BTreeMap::new()),
            notify: Notify::new(),
        }
    }
}

impl Reports {
    /// Arms the first attempt of one run.
    pub fn schedule(&self, run_id: &str) {
        self.pending.lock().expect("workflow reports").insert(
            run_id.to_string(),
            Attempt {
                tries: 0,
                due: Instant::now(),
            },
        );
        // One consumer: a wake that arrives before it waits is kept as a
        // permit instead of being dropped.
        self.notify.notify_one();
    }

    /// Arms the next attempt of one run after a failed delivery.
    pub fn retry_later(&self, run_id: &str, tries: u32) {
        let index = (tries.max(1) as usize - 1).min(BACKOFF_SECONDS.len() - 1);
        let delay = BACKOFF_SECONDS[index];
        self.pending.lock().expect("workflow reports").insert(
            run_id.to_string(),
            Attempt {
                tries,
                due: Instant::now() + Duration::from_secs(delay),
            },
        );
        self.notify.notify_one();
    }

    /// Forgets one run: its report was delivered or is undeliverable.
    pub fn clear(&self, run_id: &str) {
        self.pending
            .lock()
            .expect("workflow reports")
            .remove(run_id);
    }

    /// Waits for the next due report and answers it with its try count.
    pub async fn next(&self) -> Option<(String, u32)> {
        loop {
            let wait = {
                let mut pending = self.pending.lock().expect("workflow reports");
                let now = Instant::now();
                let due = pending
                    .iter()
                    .find(|(_, attempt)| attempt.due <= now)
                    .map(|(run_id, _)| run_id.clone());
                match due {
                    Some(run_id) => {
                        let attempt = pending.remove(&run_id).expect("a due report");
                        return Some((run_id, attempt.tries));
                    }
                    None => pending.values().map(|attempt| attempt.due).min(),
                }
            };
            match wait {
                Some(at) => tokio::select! {
                    _ = self.notify.notified() => {}
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(at)) => {}
                },
                None => self.notify.notified().await,
            }
        }
    }
}

/// Stamps the terminal run write with a pending report.
///
/// Only `completed` and `failed` runs report, and only when they name a target.
pub struct ReportSink;

impl RunObserver for ReportSink {
    fn terminal(&self, run: &mut RunRecord, _outcome: &RunOutcome) {
        if !run.state.reports() || run.report_to.is_none() {
            return;
        }
        run.report = pending_report(&run.run_id);
    }
}

/// The report record a run that reports carries before its first delivery.
pub(crate) fn pending_report(run_id: &str) -> ReportRecord {
    ReportRecord {
        state: ReportState::Pending,
        submission_id: Some(report_submission(run_id)),
    }
}

fn report_submission(run_id: &str) -> String {
    format!("workflow:{run_id}")
}

/// Attempts one delivery of a run's report.
pub async fn deliver(shared: &Shared, run_id: &str) -> Delivery {
    let run = match read_for_delivery(&shared.archive, run_id) {
        Ok(run) => run,
        Err(delivery) => return delivery,
    };
    if !run.state.reports() || run.report.state != ReportState::Pending {
        return Delivery::Delivered;
    }
    let Some(address) = run.report_to.clone() else {
        return settle(shared, &run, ReportState::Undeliverable).await;
    };
    let Some(submission_id) = run.report.submission_id.clone() else {
        return settle(shared, &run, ReportState::Undeliverable).await;
    };
    let text = report_text(shared, &run);
    let input = InputMessageData {
        submission_id: Some(submission_id),
        mode: Some(InputMode::Steer),
        blocks: vec![InputBlock::Raw {
            text,
            key: None,
            retire: false,
        }],
        user: None,
        web_search: None,
        handover: None,
    };
    match deliver_input(
        shared.sessions.as_ref(),
        &address.session_id,
        &address.branch_id,
        input,
        &shared.closing,
    )
    .await
    {
        Ok(_) => settle(shared, &run, ReportState::Delivered).await,
        Err(error) if undeliverable(&error.code) => {
            settle(shared, &run, ReportState::Undeliverable).await
        }
        Err(_) => Delivery::Retry,
    }
}

/// The record one delivery attempt is for.
///
/// A run whose record is gone has nothing to deliver; a record that cannot be
/// read now may be readable on the next attempt, so the pending report is kept
/// for the backoff instead of being discarded.
fn read_for_delivery(archive: &RunArchive, run_id: &str) -> Result<RunRecord, Delivery> {
    match archive.read_run(run_id) {
        Ok(run) => Ok(run),
        Err(ArchiveError::RunNotFound(_)) => Err(Delivery::Delivered),
        Err(error) => {
            tracing::warn!(run = %run_id, %error, "the workflow report record could not be read");
            Err(Delivery::Retry)
        }
    }
}

/// The text the report target receives.
///
/// It is the `<dim-workflow kind="report">` input the Session guide explains:
/// the run's outcome, each stage's state, a bounded preview of the final result
/// and, on the last line, what to do next.
pub fn report_text(shared: &Shared, run: &RunRecord) -> String {
    let mut body = format!(
        "Workflow \"{}\" {}: {}",
        run.name,
        run.state.name(),
        run.run_id
    );
    let activities = shared
        .archive
        .list_activities(&run.run_id)
        .unwrap_or_default();
    for activity in activities.iter().take(REPORT_ACTIVITY_LINES) {
        body.push_str(&format!(
            "\n{}: {}",
            activity
                .label
                .clone()
                .unwrap_or_else(|| activity.call_index.to_string()),
            activity.state.name()
        ));
    }
    if activities.len() > REPORT_ACTIVITY_LINES {
        body.push_str(&format!(
            "\n… {} more stages",
            activities.len() - REPORT_ACTIVITY_LINES
        ));
    }
    match run.state {
        RunState::Completed => {
            let result = shared
                .archive
                .read_result(&run.run_id)
                .ok()
                .map(|result| serde_json::to_string(&result.value).unwrap_or_default())
                .unwrap_or_default();
            if !result.is_empty() {
                body.push_str("\nresult: ");
                body.push_str(&truncate(&result, REPORT_PREVIEW_BYTES));
            }
        }
        _ => {
            if let Some(error) = &run.error {
                body.push_str(&format!("\nerror: {}: {}", error.code, error.message));
            }
        }
    }
    body.push_str(&format!(
        "\nEvery stage result is in the run archive; use the workflow tool with action \"status\" and run_id {} to read them.",
        run.run_id
    ));
    format!(
        "<dim-workflow kind=\"report\" run=\"{}\" status=\"{}\">{}</dim-workflow>",
        escaped(&run.run_id),
        escaped(run.state.name()),
        escaped(&body)
    )
}

/// Records how one delivery ended on the current record.
async fn settle(shared: &Shared, run: &RunRecord, state: ReportState) -> Delivery {
    let settled = shared.archive.with_run_lock(&run.run_id, || {
        let mut current = shared.archive.read_run(&run.run_id).ok()?;
        current.report.state = state;
        current.updated_at = now();
        shared.archive.write_run(&current).ok()?;
        let _ = shared.archive.update_index(&current);
        Some(current)
    });
    let Some(settled) = settled else {
        return Delivery::Retry;
    };
    shared.events.report_changed(&settled);
    match state {
        ReportState::Delivered => Delivery::Delivered,
        _ => Delivery::Undeliverable,
    }
}

fn undeliverable(code: &str) -> bool {
    matches!(
        code,
        "InvalidInput"
            | "rejected"
            | "session_closed"
            | "branch_missing"
            | "no_session"
            | "no_line"
            | "Closed"
            | "UnknownBranch"
            | "BranchEnded"
            | "AmbiguousSubmission"
            | "ambiguous"
    )
}

pub fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_archive::{CallerRef, RUN_FILE, RunSource, ScriptSnapshot, StartedBy};
    use crate::script_definition::source_hash;
    use std::sync::Arc;

    const SCRIPT: &str = "export const meta = {\"schema\":\"dim.workflow/script/v1\",\"name\":\"review-changes\",\"description\":\"Review\"};\nreturn 1;";

    /// A producer that inserts the only due report while the consumer is
    /// between observing the empty queue and registering its waiter still
    /// wakes it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wake_that_races_the_empty_check_is_not_lost() {
        let reports = Arc::new(Reports::default());
        let later = Instant::now() + Duration::from_secs(3600);
        {
            let mut pending = reports.pending.lock().expect("workflow reports");
            for index in 0..50_000 {
                pending.insert(
                    format!("later-{index}"),
                    Attempt {
                        tries: 0,
                        due: later,
                    },
                );
            }
        }
        let producer = {
            let reports = reports.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1));
                reports.schedule("run-due");
            })
        };

        let next = tokio::time::timeout(Duration::from_secs(10), reports.next())
            .await
            .expect("the wake is not lost");
        assert_eq!(next.map(|(run_id, _)| run_id).as_deref(), Some("run-due"));
        producer.join().unwrap();
    }

    /// A record that cannot be opened keeps the pending report for the backoff
    /// instead of discarding it; a missing run has nothing to deliver.
    #[test]
    fn an_unreadable_record_retries_instead_of_dropping_its_report() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let run = RunRecord::new(
            "run-1",
            "review-changes",
            RunSource::Submit,
            StartedBy::Tool,
            "/workspace",
            CallerRef {
                session_id: "session-1".into(),
                branch_id: "branch-1".into(),
                call_id: "call-1".into(),
            },
            ScriptSnapshot::new(source_hash(SCRIPT.as_bytes())),
        );
        archive.create_run(&run, SCRIPT, "{}").unwrap();
        assert!(read_for_delivery(&archive, &run.run_id).is_ok());
        assert_eq!(
            read_for_delivery(&archive, "run-missing"),
            Err(Delivery::Delivered)
        );

        let path = archive.run_dir(&run.run_id).unwrap().join(RUN_FILE);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            read_for_delivery(&archive, &run.run_id),
            Err(Delivery::Retry),
            "a temporary archive failure is retried"
        );

        std::fs::remove_dir(&path).unwrap();
        archive.write_run(&run).unwrap();
        assert!(read_for_delivery(&archive, &run.run_id).is_ok());
    }
}
