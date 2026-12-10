#[derive(Debug, Default, Clone)]
pub struct CommitState {
    committed: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CommitPlan {
    pub fresh: Vec<String>,
    pub rewritten: bool,
}

impl CommitState {
    pub fn plan(&mut self, settled: &[String]) -> CommitPlan {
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
        assert_eq!(state.plan(&ids(&["a", "b"])).fresh, ids(&["a", "b"]));
        let plan = state.plan(&ids(&["a", "b", "c"]));
        assert_eq!(
            plan,
            CommitPlan {
                fresh: ids(&["c"]),
                rewritten: false
            }
        );
        assert!(state.plan(&ids(&["a", "b", "c"])).fresh.is_empty());
    }

    #[test]
    fn a_late_row_is_appended_not_reprinted() {
        let mut state = CommitState::default();
        state.plan(&ids(&["a", "c"]));
        let plan = state.plan(&ids(&["a", "b", "c"]));
        assert!(plan.rewritten);
        assert_eq!(plan.fresh, ids(&["b"]));
        let plan = state.plan(&ids(&["a", "b", "c", "d"]));
        assert_eq!(
            plan,
            CommitPlan {
                fresh: ids(&["d"]),
                rewritten: false
            }
        );
    }
}
