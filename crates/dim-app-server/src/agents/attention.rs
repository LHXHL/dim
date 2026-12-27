use super::*;
use crate::agents::session_tree::lines;
use crate::protocol::{AttentionCursor, AttentionList, AttentionPage, BranchAttention};
use dim_agent_types::PendingRequestSummary;

impl SessionAttention {
    pub(crate) fn read(session: &Session) -> Self {
        let questions = session
            .session_service::<dim_agent_questions::Questions>()
            .map(|owner| owner.pending_summary())
            .unwrap_or_default();
        let elicitations = session
            .session_service::<crate::mcp::McpSession>()
            .map(|owner| crate::mcp::pending_elicitation_summary(&owner))
            .unwrap_or_default();
        let approvals = lines(session)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|branch| {
                session
                    .line(&branch.id)
                    .and_then(|owner| owner.service::<Approval>())
                    .ok()
                    .map(|owner| owner.pending_summary())
            });
        Self::from_pending(questions, elicitations, approvals)
    }

    fn from_pending(
        questions: PendingRequestSummary,
        elicitations: PendingRequestSummary,
        approvals: impl IntoIterator<Item = PendingRequestSummary>,
    ) -> Self {
        let mut attention = Self {
            pending_question_count: questions.count,
            pending_elicitation_count: elicitations.count,
            last_attention_at: questions
                .oldest_at
                .into_iter()
                .chain(elicitations.oldest_at)
                .min(),
            ..Self::default()
        };
        for branch in approvals {
            attention.pending_approval_count += branch.count;
            attention.last_attention_at = attention
                .last_attention_at
                .into_iter()
                .chain(branch.oldest_at)
                .min();
        }
        attention
    }
}

impl AgentDirectory {
    pub(crate) fn attention_snapshot(&self, session_id: &str) -> Option<(u32, SessionAttention)> {
        let (version, session) = {
            let directory = self.inner.lock().expect("agent index");
            let (agent, version) = directory.versions.get(session_id)?;
            (
                *version,
                directory
                    .agents
                    .get(agent)
                    .and_then(|entry| entry.host.agent.get_session(session_id)),
            )
        };
        Some((
            version,
            session
                .as_ref()
                .map(SessionAttention::read)
                .unwrap_or_default(),
        ))
    }
}

impl AgentIndex {
    pub(crate) fn attention_page(
        &self,
        params: AttentionList,
        version: u32,
    ) -> Result<AttentionPage, RpcError> {
        let limit = params.limit.unwrap_or(50);
        if !(1..=200).contains(&limit) {
            return Err(RpcError::invalid(
                "attention limit must be between 1 and 200",
            ));
        }
        let mut sessions: Vec<_> = self
            .hosts()
            .into_iter()
            .flat_map(|host| host.agent.sessions())
            .filter(|session| {
                params
                    .cursor
                    .as_ref()
                    .is_none_or(|after| session.id() >= after.session_id.as_str())
                    && self.version_of(session.id()).is_some_and(|v| v <= version)
            })
            .collect();
        sessions.sort_unstable_by(|a, b| a.id().cmp(b.id()));
        let mut branches: Vec<BranchAttention> = Vec::new();
        for session in sessions {
            let questions = session
                .session_service::<dim_agent_questions::Questions>()
                .map(|questions| questions.pending_by_branch())
                .unwrap_or_default();
            let elicitations = session
                .session_service::<crate::mcp::McpSession>()
                .map(|owner| crate::mcp::pending_elicitation_by_branch(&owner))
                .unwrap_or_default();
            let mut lines = lines(&session).unwrap_or_default();
            lines.sort_unstable_by(|a, b| a.id.cmp(&b.id));
            for branch in lines {
                let key = AttentionCursor {
                    session_id: session.id().into(),
                    branch_id: branch.id,
                };
                if params.cursor.as_ref().is_some_and(|after| key <= *after) {
                    continue;
                }
                let asked = questions.get(&key.branch_id).copied().unwrap_or_default();
                let elicited = elicitations
                    .get(&key.branch_id)
                    .copied()
                    .unwrap_or_default();
                let approvals = session
                    .line(&key.branch_id)
                    .and_then(|owner| owner.service::<Approval>())
                    .map(|a| a.pending_summary())
                    .unwrap_or_default();
                if asked.count + elicited.count + approvals.count == 0 {
                    continue;
                }
                if branches.len() == limit {
                    return Ok(AttentionPage {
                        next_cursor: branches.last().map(|row| row.key.clone()),
                        branches,
                    });
                }
                branches.push(BranchAttention {
                    key,
                    attention: SessionAttention::from_pending(asked, elicited, [approvals]),
                });
            }
        }
        Ok(AttentionPage {
            branches,
            next_cursor: None,
        })
    }
}
