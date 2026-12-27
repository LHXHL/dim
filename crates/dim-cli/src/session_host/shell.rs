use super::*;

pub(super) enum ShellState {
    Request {
        id: u64,
        run_id: String,
        branch_id: String,
        command: String,
        private: bool,
        after_seq: u64,
        stop_requested: bool,
        recorded_seq: Option<u64>,
    },
    Detached {
        run_id: String,
        branch_id: String,
        command: String,
        private: bool,
        after_seq: u64,
        stop_requested: bool,
        poll_at: Instant,
    },
}

impl ShellState {
    pub(super) fn run_id(&self) -> &str {
        match self {
            Self::Request { run_id, .. } | Self::Detached { run_id, .. } => run_id,
        }
    }

    pub(super) fn stop_requested(&self) -> bool {
        match self {
            Self::Request { stop_requested, .. } | Self::Detached { stop_requested, .. } => {
                *stop_requested
            }
        }
    }

    pub(super) fn set_stop_requested(&mut self, value: bool) {
        match self {
            Self::Request { stop_requested, .. } | Self::Detached { stop_requested, .. } => {
                *stop_requested = value;
            }
        }
    }

    pub(super) fn take_recorded(&mut self) -> Option<u64> {
        match self {
            Self::Request { recorded_seq, .. } => recorded_seq.take(),
            Self::Detached { .. } => None,
        }
    }

    pub(super) fn into_detached(self, poll_at: Instant) -> Self {
        match self {
            Self::Request {
                run_id,
                branch_id,
                command,
                private,
                after_seq,
                stop_requested,
                ..
            }
            | Self::Detached {
                run_id,
                branch_id,
                command,
                private,
                after_seq,
                stop_requested,
                ..
            } => Self::Detached {
                run_id,
                branch_id,
                command,
                private,
                after_seq,
                stop_requested,
                poll_at,
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShellList {
    pub(super) runs: Vec<ShellListRun>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShellListRun {
    pub(super) run_id: String,
}

pub(super) fn recorded_shell_result(sequence: u64) -> crate::model::shell::ShellResult {
    crate::model::shell::ShellResult {
        status: "completed".into(),
        exit_code: None,
        signal: None,
        reason: None,
        output: String::new(),
        truncated: false,
        recorded: Some(crate::model::shell::Recorded::Written { sequence }),
    }
}

pub(super) struct OutputWatch {
    pub(super) target: TaskTarget,
    pub(super) poll_at: Option<tokio::time::Instant>,
}

pub(super) enum OpeningRead {
    Catalog(ModelId),
    Permissions { line: String, generation: u64 },
    Skills,
}

impl Worker {
    pub(super) fn shell_poll_at(&self) -> Option<Instant> {
        if self.shell_list_request.is_some() {
            return None;
        }
        match &self.shell {
            Some(ShellState::Detached { poll_at, .. }) => Some(*poll_at),
            _ => None,
        }
    }

    pub(super) async fn poll_detached_shell(&mut self) -> crate::Result<()> {
        if self.session_id.is_empty() || !matches!(self.shell, Some(ShellState::Detached { .. })) {
            return Ok(());
        }
        let id = self
            .client
            .send("shell.list", json!({"sessionId": self.session_id}))
            .await?;
        self.shell_list_request = Some(id);
        if let Some(ShellState::Detached { poll_at, .. }) = &mut self.shell {
            *poll_at = Instant::now() + SHELL_LIST_INTERVAL;
        }
        Ok(())
    }

    pub(super) fn watch_task_output(&mut self, target: Option<TaskTarget>) {
        if let Some((_, current)) = &mut self.output_request {
            *current = false;
        }
        self.output = target.map(|target| OutputWatch {
            target,
            poll_at: Some(tokio::time::Instant::now()),
        });
    }

    pub(super) async fn poll_task_output(&mut self) -> crate::Result<()> {
        let output = self
            .output
            .as_mut()
            .expect("a visible output detail schedules the read");
        let id = self
            .client
            .send(
                "session.exec.output",
                json!({
                    "sessionId": self.session_id, "branchId": output.target.branch_id,
                    "taskId": output.target.task_id,
                }),
            )
            .await?;
        output.poll_at = None;
        self.output_request = Some((id, true));
        Ok(())
    }
}
