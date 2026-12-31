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
        resident_overflow(
            resident_parts(self.view, self.model, baseline, &[], None),
            self.model,
        )
    }

    fn imported_tail(&self) -> Option<Vec<Message>> {
        let Some(checkpoint) = &self.view.checkpoint else {
            return Some(vec![]);
        };
        let data = self
            .view
            .reused_compaction
            .as_ref()
            .or_else(|| self.view.context.compaction())?;
        let ContextCompactionResult::Completed {
            diagnostics,
            strategy,
            ..
        } = &data.outcome
        else {
            return None;
        };
        let messages = if diagnostics
            .strategy
            .details
            .get("tokenEstimateUnavailable")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            checkpoint.replacement.get(1..)?
        } else if strategy == "fallback"
            && let Some(parts) = checkpoint.replacement_parts
            && parts.strategy > 1
        {
            checkpoint.replacement.get(1..parts.strategy as usize)?
        } else {
            return Some(vec![]);
        };
        let mut remaining = self.excerpt_cap() / 2.;
        let mut tail = Vec::new();
        let handle = format!("[event {}]", checkpoint.retain_from);
        let mut need_reply = !self
            .pins
            .iter()
            .any(|pin| pin.message.role == Role::Assistant);
        let mut has_user = false;
        for message in messages.iter().rev() {
            if message.role != Role::User && !(message.role == Role::Assistant && need_reply) {
                continue;
            }
            let text = message_text(message);
            if text.is_empty() {
                continue;
            }
            let share = if message.role == Role::Assistant && !has_user {
                remaining / 2.
            } else {
                remaining
            };
            let mut excerpt = Message::text(message.role, &text);
            if self.cost(&excerpt) > share {
                excerpt = self.shortened(&excerpt, &text, &handle, share);
            }
            let cost = self.cost(&excerpt);
            if cost > share {
                break;
            }
            remaining -= cost;
            has_user |= message.role == Role::User;
            need_reply &= message.role != Role::Assistant;
            tail.push(excerpt);
        }
        tail.reverse();
        has_user.then_some(tail)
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
        let imported = self.imported_tail()?;
        let imported_tokens: f64 = imported.iter().map(|m| self.cost(m)).sum();
        let size = self.cost(&message) + imported_tokens;
        let mut messages = vec![message];
        messages.extend(imported);
        let limit = self.limit(&self.view.history, cuts, size);
        let original = self.model.count_tokens(&self.view.prepared);
        let ceiling = input_budget(self.model).min(original.next_down());
        let attempt = |cut: &CompactionCut, messages| {
            let composed = self.compose(
                cut.entry,
                cut.retain_from.clone(),
                messages,
                ceiling,
                self.excerpt_cap() - imported_tokens,
            );
            (composed.latest_fits && composed.tokens <= ceiling).then_some(composed)
        };
        if let Some(index) = limit
            && index + 1 < cuts.len()
            && let Some(composed) = attempt(&cuts[index], messages.clone())
        {
            return Some(composed);
        }
        if let Some(composed) = attempt(last, messages) {
            return Some(composed);
        }
        let previous = previous?;
        let mut bytes = previous.len() / 2;
        while bytes > 0 {
            if let Some(composed) = attempt(
                last,
                vec![crate::history::summary_message(&truncate_middle(
                    &previous, bytes,
                ))],
            ) {
                return Some(composed);
            }
            bytes /= 2;
        }
        attempt(last, vec![note])
    }
}
