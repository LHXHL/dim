use crate::{
    prompt::{Prompt, PromptConfigure, PromptSourceAdoption},
    prompt_sources::{self, SESSION, sha256_version},
    prompt_state::PromptSnapshot,
};
use dim_agent_runtime::{AgentError, ConfigureOutcome, Result, Session};
use dim_agent_types::{
    EventKind, ExtensionEvent, PromptDelivery, PromptEntry, PromptScope, ROOT_BRANCH_ID,
};
use serde::{Deserialize, Serialize};

const APPEND: &str = "dim/host-append";

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Creation {
    append_bytes: Option<usize>,
}

fn appended(body: &str, scope: PromptScope) -> Option<PromptEntry> {
    (!body.is_empty()).then(|| PromptEntry {
        source: APPEND.into(),
        version: sha256_version(body),
        body: body.into(),
        scope,
        delivery: PromptDelivery::System,
        order: 51,
    })
}

impl Creation {
    pub fn capture(system: &mut String, append: Option<&str>) -> Self {
        if let Some(text) = append {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(text);
        }
        Self {
            append_bytes: append.map(str::len),
        }
    }

    fn split<'a>(&self, system: &'a str) -> Result<(&'a str, &'a str)> {
        let Some(bytes) = self.append_bytes else {
            return Ok((system, ""));
        };
        let invalid = || AgentError::Storage("invalid host prompt boundary".into());
        let (prefix, append) = system
            .split_at_checked(system.len().checked_sub(bytes).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        let base = if prefix.is_empty() {
            prefix
        } else {
            prefix.strip_suffix("\n\n").ok_or_else(invalid)?
        };
        Ok((base, append))
    }

    pub async fn record(&self, session: &Session) -> Result<()> {
        let root = session.line(ROOT_BRANCH_ID)?;
        let (base, append) = self.split(&session.config().system_prompt)?;
        if self.append_bytes.is_some() {
            let scope = PromptScope::Branch {
                timeline: ROOT_BRANCH_ID.into(),
            };
            let source = |name: &str, entry| PromptSourceAdoption {
                target: dim_agent_runtime::PromptSourceTarget {
                    source: name.into(),
                    scope: scope.clone(),
                },
                entry,
                version: None,
            };
            let request = PromptConfigure {
                model: root
                    .get::<PromptSnapshot>()
                    .and_then(|state| state.configuration)
                    .is_none()
                    .then(|| session.config().model.clone()),
                sources: vec![
                    source(
                        SESSION,
                        prompt_sources::session_entry(base.into(), scope.clone()),
                    ),
                    source(APPEND, appended(append, scope.clone())),
                ],
                reload: Vec::new(),
            };
            let outcome = root
                .service::<Prompt>()?
                .configure(request)
                .await
                .map_err(|error| AgentError::fault("host prompt", error.to_string()))?;
            if outcome == ConfigureOutcome::Superseded {
                return Err(AgentError::Cancelled(
                    "initial host prompt superseded".into(),
                ));
            }
        }
        let event = ExtensionEvent::new(
            "host-config",
            "created",
            serde_json::to_value(self).expect("serializable host prompt boundary"),
        )
        .expect("host configuration extension");
        let written = root.timeline().append(EventKind::Extension(event).into())?;
        root.reached(written.sequence).await?;
        Ok(())
    }
}
