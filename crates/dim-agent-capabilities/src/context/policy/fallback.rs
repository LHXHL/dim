use super::*;

impl StepOutcome {
    pub(super) fn needs_fallback(&self, model: &dyn ContextModel) -> bool {
        match self {
            Self::Completed { composed, .. } => composed.tokens > input_budget(model),
            Self::Failed {
                error: HostError::Failed { kind, model, .. },
                ..
            } => match model.as_deref().map(|failure| failure.kind) {
                Some(ModelFailureKind::Unknown) | None => !matches!(
                    kind,
                    HostErrorKind::Transport
                        | HostErrorKind::OwnerClosed
                        | HostErrorKind::NoAvailableModel
                        | HostErrorKind::Http {
                            status: Some(401..=404 | 408 | 429 | 500..=599),
                            ..
                        }
                ),
                Some(kind) => !matches!(
                    kind,
                    ModelFailureKind::Network
                        | ModelFailureKind::RateLimited
                        | ModelFailureKind::ServerError
                        | ModelFailureKind::AuthRejected
                        | ModelFailureKind::QuotaExhausted
                        | ModelFailureKind::NotFound
                ),
            },
            _ => false,
        }
    }

    pub(super) fn fallback_diagnostics(self) -> StrategyDiagnostics {
        let mut details = JsonObject::new();
        let original = match self {
            Self::Completed { diagnostics, .. } => Some(diagnostics),
            Self::Failed {
                diagnostics, error, ..
            } => {
                details.insert("summaryError".into(), error.to_string().into());
                diagnostics
            }
            _ => unreachable!("only a failed or oversized summary needs fallback"),
        };
        StrategyDiagnostics {
            model_call_count: original.as_ref().map_or(0, |stats| stats.model_call_count),
            model_usage: original.and_then(|stats| stats.model_usage),
            record: CompactionStrategyRecord {
                kind: "fallback".into(),
                details,
            },
        }
    }
}

impl Retention<'_> {
    pub(super) fn fixed_overflow(&self) -> Option<String> {
        let baseline = self
            .view
            .history
            .last()
            .map_or(&[][..], |entry| &entry.baseline);
        let fixed = project(
            &self.view.request,
            self.view.prefix_len,
            &[],
            None,
            (&[], 0),
            baseline,
            &[],
        );
        let total = self.model.count_tokens(&fixed);
        let budget = input_budget(self.model);
        if total <= budget {
            return None;
        }
        insufficient_space(
            resident_parts(self.view, self.model, baseline, &[], None),
            total,
            budget,
        )
        .map(overflow_message)
    }

    pub(super) fn recovery_ceiling(&self) -> f64 {
        let original = self.model.count_tokens(&self.view.prepared);
        input_budget(self.model).min(original.next_down())
    }

    pub(super) fn fallback(&self, cuts: &[CompactionCut]) -> Option<Composed> {
        let last = cuts.last()?;
        let previous = self.view.checkpoint.as_ref().and_then(|checkpoint| {
            let first = checkpoint.replacement.first()?;
            crate::history::recorded_summary(first)
        });
        let note = Message::text(
            Role::User,
            "Earlier conversation has no summary. Use Recall to retrieve it.",
        );
        let message = previous
            .as_deref()
            .map(crate::history::summary_message)
            .unwrap_or_else(|| note.clone());
        let limit = self.limit(&self.view.history, cuts, self.cost(&message));
        let ceiling = self.recovery_ceiling();
        let attempt = |cut: &CompactionCut, message: Message| {
            let composed = self.compose(cut.entry, cut.retain_from.clone(), vec![message], ceiling);
            (composed.latest_fits && composed.tokens <= ceiling).then_some(composed)
        };
        if let Some(index) = limit
            && index + 1 < cuts.len()
            && let Some(composed) = attempt(&cuts[index], message.clone())
        {
            return Some(composed);
        }
        if let Some(composed) = attempt(last, message) {
            return Some(composed);
        }
        let previous = previous?;
        let mut bytes = previous.len() / 2;
        while bytes > 0 {
            if let Some(composed) = attempt(
                last,
                crate::history::summary_message(&truncate_middle(&previous, bytes)),
            ) {
                return Some(composed);
            }
            bytes /= 2;
        }
        attempt(last, note)
    }
}
