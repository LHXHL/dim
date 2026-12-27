use dim_agent_types::{GoalRead, InputBlock};
use dim_client::wire::EventContent;

#[derive(Default)]
pub(crate) struct State {
    pub read: Option<GoalRead>,
    pub dirty: u64,
    pub reading: bool,
}

impl State {
    pub fn adopt(&mut self, read: GoalRead) -> bool {
        if self
            .read
            .as_ref()
            .is_some_and(|old| old.through > read.through)
        {
            return false;
        }
        let changed = self.read.as_ref().is_none_or(|old| old.goal != read.goal);
        self.read = Some(read);
        changed
    }

    pub fn stale(&self) -> bool {
        self.read
            .as_ref()
            .is_some_and(|read| read.through < self.dirty)
    }
}

pub(crate) fn marked(content: &EventContent) -> bool {
    matches!(content, EventContent::Input(data) if data.blocks.iter().any(|InputBlock::Raw { key, text, .. }| {
        key.as_deref().is_some_and(|key| key.starts_with("goal:")) || text.starts_with("<dim-goal ")
    }))
}
