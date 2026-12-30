use super::{WINDOW_PAGE_EVENTS, rising_chain};
use crate::host::HostError;
use dim_agent_runtime::{QueryOutput, QueryPage, QuerySelect, Timeline, TimelineQueryScope};
use dim_agent_types::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Running {
    commands: BTreeMap<String, ExecStartedData>,
    members: BTreeMap<String, String>,
}

impl Running {
    pub(super) async fn read(timeline: &Timeline, through: u64) -> Result<Self, HostError> {
        let mut running = Self::default();
        let mut query = rising_chain(
            None,
            through,
            &[
                "session/forked",
                "import/imported",
                "exec/started",
                "exec/ended",
                "collaboration/request",
                "collaboration/delivered",
                "collaboration/result",
            ],
            QuerySelect::Events,
            QueryPage {
                limit: WINDOW_PAGE_EVENTS,
                after: None,
            },
        );
        query.scope = TimelineQueryScope::Branch;
        loop {
            let page = timeline
                .query(query.clone())
                .await
                .map_err(|e| HostError::failed(e.to_string()))?;
            let QueryOutput::Events { events } = page.result else {
                unreachable!("running work events")
            };
            for row in events {
                match &row.event.kind {
                    EventKind::ExecStarted(data) => {
                        running.commands.insert(data.task_id.clone(), data.clone());
                    }
                    EventKind::ExecEnded(data) => {
                        running.commands.remove(&data.task_id);
                    }
                    EventKind::CollaborationRequest(data) => {
                        let target = match &data.target {
                            CollaborationTarget::Agent { agent_id } => {
                                format!("agentId={agent_id}")
                            }
                            CollaborationTarget::Member {
                                agent_id,
                                session_id,
                            } => format!("agentId={agent_id} sessionId={session_id}"),
                            CollaborationTarget::Temporary { profile } => {
                                format!("name={}", profile.name)
                            }
                        };
                        running.members.insert(
                            row.event.id.clone(),
                            format!("starting delegate {target} requestId={}", row.event.id),
                        );
                    }
                    EventKind::CollaborationDelivered(data) => match &data.delivery {
                        CollaborationDelivery::Ok {
                            agent_id,
                            session_id,
                            ..
                        } => {
                            if let Some(line) = running.members.get_mut(&data.op_event_id) {
                                *line = format!(
                                    "running delegate agentId={agent_id} sessionId={session_id}"
                                );
                            }
                        }
                        CollaborationDelivery::Error { .. } => {
                            running.members.remove(&data.op_event_id);
                        }
                    },
                    EventKind::CollaborationResult(data) => {
                        running.members.remove(&data.request_event_id);
                    }
                    EventKind::SessionForked(_) | EventKind::Extension(_) => {
                        running = Self::default()
                    }
                    _ => unreachable!("only selected lifecycle events"),
                }
            }
            let Some(next) = page.next else { break };
            query.page.as_mut().unwrap().after = Some(next);
        }
        Ok(running)
    }

    pub(super) fn lines(&self, brief: bool) -> Vec<String> {
        self.commands
            .values()
            .map(|data| {
                if brief {
                    return format!("running command taskId={}", data.task_id);
                }
                let env = data
                    .env
                    .as_ref()
                    .map_or_else(String::new, |env| format!(" env={env}"));
                format!(
                    "running command taskId={} output={}{env}: {}",
                    data.task_id, data.output_path, data.description
                )
            })
            .chain(self.members.values().cloned())
            .collect()
    }

    pub(super) fn covers(&self, effect: &ToolEffect) -> bool {
        let ToolEffect::CommandRun {
            command,
            exit_code: None,
            signal: None,
        } = effect
        else {
            return false;
        };
        let first = command.lines().next().unwrap_or_default();
        self.commands.values().any(|data| {
            first == data.description || first.strip_suffix('…') == Some(&data.description)
        })
    }
}
