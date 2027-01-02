use super::*;
use dim_agent_runtime::{TimelineReadScope, TimelineReadSegment};
use serde_json::Value;

#[derive(Default)]
pub(super) struct Recovery {
    started: bool,
    pub created: bool,
    pub ended: bool,
    note: Option<u64>,
    interrupted: bool,
    turn: bool,
    goal: bool,
    temporary_connection: Option<bool>,
    had_temporary_connection: bool,
    uncertain: bool,
    pending: BTreeSet<Work>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Work {
    Input(String),
    Compact(u64),
    Compaction(u64),
    Model(String, String),
    Tool(String),
    Command(String),
    Wake(String),
    Approval(String),
    Delegation(String),
    Delivery(String),
}

fn text(value: &QueryValue) -> Option<&str> {
    match value {
        QueryValue::Value { value } => value.as_str(),
        _ => None,
    }
}

fn number(value: &QueryValue) -> Option<u64> {
    match value {
        QueryValue::Value { value } => value.as_u64(),
        _ => None,
    }
}

fn temporary_connection(metadata: &QueryValue) -> Option<bool> {
    match metadata {
        QueryValue::Missing => Some(false),
        QueryValue::Value { value } => {
            let metadata = RequestMetadata::deserialize(value).ok()?;
            Some(
                metadata.logical_provider().is_none()
                    && metadata.startup.is_some_and(|s| s.connection.is_some()),
            )
        }
        _ => None,
    }
}

impl Recovery {
    pub(super) fn needs_start(&self) -> bool {
        self.temporary_connection == Some(true)
            || self.uncertain
            || self.turn
            || self.goal
            || !self.pending.is_empty()
    }

    fn observe(&mut self, fields: &[QueryValue], note_key: &str) -> Option<()> {
        let [
            kind,
            at,
            id,
            mode,
            user,
            input,
            keys,
            tags,
            command,
            start,
            turn,
            request,
            call,
            task,
            status,
            scope,
            approval,
            goal,
            op,
            delegation,
        ] = fields
        else {
            unreachable!("recovery projections")
        };
        let at = number(at)?;
        let id = text(id)?;
        match text(kind)? {
            "branch/start" => {
                self.started = true;
                self.interrupted = false;
            }
            "branch/resume" | "session/forked" => self.interrupted = false,
            "branch/end" => self.ended = true,
            "input/message" => {
                self.created |= self.started
                    && (text(mode) == Some("queue")
                        || (*mode == QueryValue::Missing && *user != QueryValue::Missing));
                self.pending.insert(Work::Input(id.into()));
                if let QueryValue::Elements { values } = keys
                    && values.iter().any(|key| text(key) == Some(note_key))
                {
                    self.note = Some(at);
                }
                if let QueryValue::Value {
                    value: Value::Array(tags),
                } = tags
                {
                    for tag in tags {
                        if let Some(wake) = tag
                            .as_str()?
                            .strip_prefix(crate::workspace_tools::background::WAKE_RESULT_TAG)
                        {
                            self.pending.remove(&Work::Wake(wake.into()));
                        }
                    }
                }
            }
            "input/withdraw" => {
                self.pending.insert(Work::Input(text(input)?.into()));
            }
            "input/applied" if text(mode) != Some("append") => {}
            "input/applied" | "input/consumed" | "input/deleted" => {
                self.pending.remove(&Work::Input(text(input)?.into()));
            }
            "context/compact" => {
                self.pending.insert(Work::Compact(at));
            }
            "context/compaction-start" | "context/compaction" => {
                if let Some(command) = number(command) {
                    self.pending.remove(&Work::Compact(command));
                }
                if text(kind)? == "context/compaction-start" {
                    self.pending.insert(Work::Compaction(at));
                } else if let Some(start) = number(start) {
                    self.pending.remove(&Work::Compaction(start));
                }
            }
            "turn/start" => self.turn = true,
            "turn/end" => self.turn = false,
            "model/call" | "step/model-start" => {
                self.pending
                    .insert(Work::Model(text(turn)?.into(), text(request)?.into()));
            }
            "step/model-output-end" => {
                self.pending
                    .remove(&Work::Model(text(turn)?.into(), text(request)?.into()));
            }
            "step/tool-call" => {
                self.pending.insert(Work::Tool(id.into()));
            }
            "step/tool-result" => {
                if let Some(call) = text(call) {
                    self.pending.remove(&Work::Tool(call.into()));
                }
            }
            "stop/interrupt" => self.interrupted |= text(scope)? == "branch",
            "exec/started" => {
                self.pending.insert(Work::Command(text(task)?.into()));
            }
            "exec/ended" => {
                self.pending.remove(&Work::Command(text(task)?.into()));
                if !self.interrupted && matches!(text(status)?, "completed" | "failed") {
                    self.pending.insert(Work::Wake(id.into()));
                }
            }
            "approval/request" => {
                self.pending.insert(Work::Approval(text(approval)?.into()));
            }
            "approval/respond" | "approval/cancelled" => {
                self.pending.remove(&Work::Approval(text(approval)?.into()));
            }
            "goal/state" => self.goal = text(goal)? == "active",
            "collaboration/request" => {
                self.pending.insert(Work::Delegation(id.into()));
            }
            "collaboration/result" => {
                self.pending
                    .remove(&Work::Delegation(text(delegation)?.into()));
            }
            "collaboration/cancel" | "collaboration/close" | "collaboration/message" => {
                self.pending.insert(Work::Delivery(id.into()));
            }
            "collaboration/delivered" => {
                let op = text(op)?;
                self.pending.remove(&Work::Delivery(op.into()));
                if text(status)? == "error" {
                    self.pending.remove(&Work::Delegation(op.into()));
                }
            }
            _ => unreachable!("recovery kinds"),
        }
        Some(())
    }
}

impl TimelineTree {
    pub(super) async fn recovery(
        &self,
        mut segments: Vec<TimelineReadSegment>,
        order: &[String],
        branches: &BTreeMap<String, StoredBranch>,
    ) -> Result<BTreeMap<String, Recovery>> {
        let mut recovery = BTreeMap::new();
        let note_key = line_key();
        for batch in segments.chunks(500) {
            let mut notes = Vec::new();
            for segment in batch {
                recovery.insert(segment.branch_id.clone(), Recovery::default());
            }
            self.scan(
                batch.to_vec(),
                &[
                    "branch/start",
                    "branch/resume",
                    "branch/end",
                    "session/forked",
                    "input/message",
                    "input/withdraw",
                    "input/applied",
                    "input/consumed",
                    "input/deleted",
                    "context/compact",
                    "context/compaction-start",
                    "context/compaction",
                    "turn/start",
                    "turn/end",
                    "model/call",
                    "step/model-start",
                    "step/model-output-end",
                    "step/tool-call",
                    "step/tool-result",
                    "stop/interrupt",
                    "exec/started",
                    "exec/ended",
                    "approval/request",
                    "approval/respond",
                    "approval/cancelled",
                    "goal/state",
                    "collaboration/request",
                    "collaboration/result",
                    "collaboration/cancel",
                    "collaboration/close",
                    "collaboration/message",
                    "collaboration/delivered",
                ],
                &[
                    "kind",
                    "position.sequence",
                    "id",
                    "data.mode",
                    "data.user.content[].type",
                    "data.input_id",
                    "data.blocks[].key",
                    "tags",
                    "data.command",
                    "data.start",
                    "data.turn_id",
                    "data.request_id",
                    "data.call_event_id",
                    "data.task_id",
                    "data.status",
                    "data.scope",
                    "data.approval_id",
                    "data.state.kind",
                    "data.op_event_id",
                    "data.request_event_id",
                ],
                |branch, fields| {
                    let line = recovery.get_mut(branch).expect("scanned branch");
                    if line.observe(fields, &note_key).is_none() {
                        line.uncertain = true;
                    }
                },
            )
            .await?;
            for segment in batch {
                if let Some(at) = recovery[&segment.branch_id].note {
                    notes.push(TimelineReadSegment {
                        from: at,
                        through: at,
                        stored_through: at,
                        ..segment.clone()
                    });
                }
            }
            if !notes.is_empty() {
                self.scan(
                    notes,
                    &["input/message"],
                    &[
                        "id",
                        "data.blocks[].key",
                        "data.blocks[].text",
                        "data.blocks[].retire",
                    ],
                    |branch, fields| {
                        let (_, body, retired) = block_fields(&note_key, fields);
                        if !retired && default_attribute(&body) == Some(true) {
                            recovery.get_mut(branch).expect("branch note").uncertain = true;
                        }
                    },
                )
                .await?;
            }
        }
        if segments.is_empty() {
            return Ok(recovery);
        }
        recovery.insert(ROOT_BRANCH_ID.into(), Recovery::default());
        segments.extend(
            self.stored()
                .scope(ROOT_BRANCH_ID, 1, branches[ROOT_BRANCH_ID].sequence)
                .segments,
        );
        for batch in segments.chunks(500) {
            self.scan(
                batch.to_vec(),
                &["context/configured"],
                &["data.settings.metadata"],
                |branch, fields| {
                    let line = recovery.get_mut(branch).expect("scanned branch");
                    if let Some(temporary) = temporary_connection(&fields[0]) {
                        line.temporary_connection = Some(temporary);
                        line.had_temporary_connection |= temporary;
                    } else {
                        line.uncertain = true;
                    }
                },
            )
            .await?;
        }
        for id in order {
            if let Some(parent) = &branches[id].info.parent
                && recovery
                    .get(parent)
                    .is_none_or(|p| p.had_temporary_connection || p.uncertain)
                && let Some(child) = recovery.get_mut(id)
            {
                child.had_temporary_connection = true;
                child.temporary_connection.get_or_insert(true);
            }
        }
        Ok(recovery)
    }

    async fn scan(
        &self,
        segments: Vec<TimelineReadSegment>,
        kinds: &[&str],
        fields: &[&str],
        mut observe: impl FnMut(&str, &[QueryValue]),
    ) -> Result<()> {
        let last = segments.last().expect("nonempty batch");
        let scope = TimelineReadScope {
            key: TimelineKey {
                session_id: self.session_id.clone(),
                branch_id: last.branch_id.clone(),
            },
            through: last.through,
            segments,
        };
        let query = QuerySpec {
            filter: Some(QueryFilter::In {
                value: QueryOperand::Field {
                    path: "kind".into(),
                },
                values: kinds.iter().copied().map(Value::from).collect(),
            }),
            select: QuerySelect::Fields {
                fields: std::iter::once("position.branch_id")
                    .chain(fields.iter().copied())
                    .map(String::from)
                    .collect(),
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        };
        let mut page = QueryPage {
            limit: NonZeroU64::new(1024).unwrap(),
            after: None,
        };
        loop {
            let reply = tokio::select! {
                result = self.store.query(&scope, &query, Some(&page)) => result?,
                _ = self.cancel.cancelled() => return Err(AgentError::Cancelled("branch restore".into())),
            };
            self.step_finished().await;
            let QueryOutput::Rows { rows } = reply.result else {
                unreachable!("branch recovery")
            };
            for row in rows {
                observe(text(&row.values[0]).expect("branch id"), &row.values[1..]);
            }
            let Some(next) = reply.next else {
                return Ok(());
            };
            page.after = Some(next);
        }
    }
}
