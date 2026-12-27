#[derive(Debug, Default, Clone)]
pub struct CommitState {
    committed: Vec<String>,
    inherited_reordered: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CommitPlan {
    pub fresh: Vec<String>,
    pub rewritten: bool,
}

impl CommitState {
    pub fn inherited_reordered(&self) -> bool {
        self.inherited_reordered
    }

    pub fn plan(&mut self, settled: &[String], inherited: impl FnOnce() -> bool) -> CommitPlan {
        let committed = &self.committed;
        let extends = committed.is_empty()
            || (settled.len() >= committed.len()
                && settled.get(committed.len() - 1) == committed.last());
        let plan = if extends {
            CommitPlan {
                fresh: settled[committed.len().min(settled.len())..].to_vec(),
                rewritten: false,
            }
        } else {
            let seen: std::collections::HashSet<&String> = committed.iter().collect();
            CommitPlan {
                fresh: settled
                    .iter()
                    .filter(|id| !seen.contains(id))
                    .cloned()
                    .collect(),
                rewritten: true,
            }
        };
        self.committed = settled.to_vec();
        if plan.rewritten {
            self.inherited_reordered = inherited();
        }
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn extension_commits_only_the_new_tail() {
        let mut state = CommitState::default();
        assert_eq!(
            state.plan(&ids(&["a", "b"]), || false).fresh,
            ids(&["a", "b"])
        );
        let plan = state.plan(&ids(&["a", "b", "c"]), || false);
        assert_eq!(
            plan,
            CommitPlan {
                fresh: ids(&["c"]),
                rewritten: false
            }
        );
        assert!(
            state
                .plan(&ids(&["a", "b", "c"]), || false)
                .fresh
                .is_empty()
        );
    }

    #[test]
    fn a_rewrite_records_whether_inherited_rows_are_still_drawn() {
        let mut state = CommitState::default();
        state.plan(&ids(&["a", "c"]), || false);
        state.plan(&ids(&["a", "b", "c"]), || true);
        assert!(state.inherited_reordered());
        state.plan(&ids(&["a", "b"]), || false);
        assert!(!state.inherited_reordered());
    }

    #[test]
    fn a_late_row_is_appended_not_reprinted() {
        let mut state = CommitState::default();
        state.plan(&ids(&["a", "c"]), || false);
        let plan = state.plan(&ids(&["a", "b", "c"]), || false);
        assert!(plan.rewritten);
        assert_eq!(plan.fresh, ids(&["b"]));
        let plan = state.plan(&ids(&["a", "b", "c", "d"]), || false);
        assert_eq!(
            plan,
            CommitPlan {
                fresh: ids(&["d"]),
                rewritten: false
            }
        );
    }
}
