use serde::{Deserialize, Serialize};

/// Facade view of one branch, read on query: Loop's execution phase plus
/// branch lifecycle.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchStatus {
    pub running: bool,
    pub stopping: bool,
    pub closed: bool,
    pub failure: Option<String>,
}

/// What one input call did, from the append that decided it: an input with a
/// submission id the branch already holds is committed once, and only the
/// call that wrote it gets [`Self::Written`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputCommit {
    /// This call committed the event.
    Written,
    /// The branch already held an input with this submission id; this call
    /// wrote nothing and returned that one.
    Existing,
}
