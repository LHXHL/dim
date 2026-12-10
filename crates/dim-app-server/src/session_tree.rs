use dim_agent_capabilities::timeline_tree::TimelineTree;
use dim_agent_runtime::{BranchDirectory, BranchDirectoryState, Result, Session, TimelineInfo};
use std::sync::Arc;

pub(crate) fn tree(session: &Session) -> Result<Arc<TimelineTree>> {
    session.session_service::<TimelineTree>()
}

pub(crate) fn directory(session: &Session) -> Result<BranchDirectory> {
    Ok(tree(session)?.directory())
}

pub(crate) fn default_line(session: &Session) -> Result<String> {
    Ok(directory(session)?.default)
}

pub(crate) fn lines(session: &Session) -> Result<Vec<TimelineInfo>> {
    Ok(directory(session)?
        .lines
        .into_iter()
        .map(|entry| entry.info)
        .collect())
}

pub(crate) fn ended_head(session: &Session, line: &str) -> Result<Option<u64>> {
    Ok(tree(session)?
        .line(line.to_owned())
        .ok()
        .filter(|entry| entry.state == BranchDirectoryState::Ended)
        .map(|entry| entry.head))
}
