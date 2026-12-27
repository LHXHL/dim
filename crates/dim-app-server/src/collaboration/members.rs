use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use dim_agent_capabilities::agent_loop::narrative::Query;
use dim_agent_types::{CollaborationMessageMode, CollaborationOutcome, JsonObject};
use rutis::Ctx;
use rutis::host::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::agents::AgentProfile;

pub const SERVICE_COLLABORATION_MEMBERS: &str = "collaborationMembers";
pub const SERVICE_COLLABORATION_MEMBER: &str = "collaborationMember";
pub const EXTERNAL_AGENT_KIND: &str = "external-agent";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemberRegistrationError {
    #[error("{message}")]
    Invalid { message: String },
    #[error("{message}")]
    Duplicate { message: String },
    #[error("{message}")]
    Closed { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemberError {
    #[error("{message}")]
    AgentNotFound { message: String },
    #[error("{message}")]
    MemberNotFound { message: String },
    #[error("{message}")]
    Busy { message: String },
    #[error("{message}")]
    MemberClosed { message: String },
    #[error("{message}")]
    Unavailable { message: String },
    #[error("{message}")]
    InvalidInput { message: String },
    #[error("{message}")]
    Failed { message: String },
}

impl MemberError {
    pub(crate) fn from_bridge(error: rutis_bridge::session::Error) -> Self {
        Self::from_bridge_ref(&error)
    }

    fn from_bridge_ref(error: &rutis_bridge::session::Error) -> Self {
        if let Some(data) = error.data()
            && let Ok(parsed) = serde_json::from_value::<Self>(data)
        {
            return parsed;
        }
        match error {
            rutis_bridge::session::Error::Transport(message) => Self::Unavailable {
                message: message.clone(),
            },
            rutis_bridge::session::Error::Remote { message, .. } => Self::Failed {
                message: message.clone(),
            },
            other => Self::Failed {
                message: other.to_string(),
            },
        }
    }
}

impl From<rutis::host::CallError> for MemberError {
    fn from(error: rutis::host::CallError) -> Self {
        if let Some(remote) = error
            .raw()
            .and_then(|raw| raw.downcast_ref::<rutis_bridge::session::Error>())
        {
            return Self::from_bridge_ref(remote);
        }
        Self::Failed {
            message: error.message().to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemberCatalogEntry {
    pub agent_id: String,
    pub name: String,
    pub description: String,
    pub profile: MemberProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemberProfile {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dim_agent_types::optional_non_null"
    )]
    pub model: Option<dim_agent_types::ModelId>,
}

impl From<AgentProfile> for MemberProfile {
    fn from(profile: AgentProfile) -> Self {
        Self {
            name: profile.name,
            description: profile.description,
            system_prompt: profile.system_prompt,
            tools: profile.tools,
            model: profile.model,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberStatus {
    Working,
    Idle,
    Closed,
}

impl MemberStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Idle => "idle",
            Self::Closed => "closed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemberParticipant {
    pub agent_id: String,
    pub session_id: String,
    pub name: String,
    pub status: MemberStatus,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemberReadQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}

impl MemberReadQuery {
    pub(crate) fn to_narrative_query(&self) -> Result<Query, String> {
        let mut fields = JsonObject::new();
        for (key, value) in [
            ("about", &self.about),
            ("tool", &self.tool),
            ("before", &self.before),
            ("open", &self.open),
        ] {
            if let Some(text) = value {
                fields.insert(key.into(), Value::String(text.clone()));
            }
        }
        if let Some(offset) = self.offset {
            fields.insert("offset".into(), offset.into());
        }
        Query::parse("agent", &fields)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum MemberCall {
    Catalog {
        #[serde(rename = "leaderSessionId")]
        leader_session_id: String,
    },
    Members {
        #[serde(rename = "leaderSessionId")]
        leader_session_id: String,
    },
    Start {
        #[serde(rename = "leaderSessionId")]
        leader_session_id: String,
        #[serde(rename = "requestId")]
        request_id: String,
        #[serde(rename = "agentId")]
        agent_id: String,
        #[serde(rename = "sessionId", default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        cwd: String,
        #[serde(rename = "senderAgentId")]
        sender_agent_id: String,
        #[serde(rename = "senderName")]
        sender_name: String,
        prompt: String,
    },
    Wait {
        #[serde(rename = "leaderSessionId")]
        leader_session_id: String,
        #[serde(rename = "agentId")]
        agent_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "inputId")]
        input_id: String,
    },
    Cancel {
        #[serde(rename = "leaderSessionId")]
        leader_session_id: String,
        #[serde(rename = "agentId")]
        agent_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "inputId", default, skip_serializing_if = "Option::is_none")]
        input_id: Option<String>,
        reason: String,
    },
    Message {
        #[serde(rename = "leaderSessionId")]
        leader_session_id: String,
        #[serde(rename = "senderAgentId")]
        sender_agent_id: String,
        #[serde(rename = "senderName")]
        sender_name: String,
        relation: String,
        #[serde(rename = "agentId")]
        agent_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        content: String,
        mode: CollaborationMessageMode,
    },
    Read {
        #[serde(rename = "leaderSessionId")]
        leader_session_id: String,
        #[serde(rename = "agentId")]
        agent_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        query: MemberReadQuery,
    },
    Close {
        #[serde(rename = "leaderSessionId")]
        leader_session_id: String,
        #[serde(rename = "agentId")]
        agent_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum MemberReply {
    Catalog {
        agents: Vec<MemberCatalogEntry>,
    },
    Members {
        members: Vec<MemberParticipant>,
    },
    Started {
        #[serde(rename = "agentId")]
        agent_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "inputId")]
        input_id: String,
    },
    Settled {
        #[serde(
            rename = "lastTurnId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        last_turn_id: Option<String>,
        text: String,
        outcome: CollaborationOutcome,
    },
    Delivered {
        #[serde(rename = "inputId")]
        input_id: String,
    },
    Read {
        text: String,
    },
    Ack,
}

type MemberDispatch =
    Arc<dyn Fn(MemberCall) -> BoxFuture<'static, Result<MemberReply, MemberError>> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct RegisteredMemberProvider {
    pub(crate) namespace: String,
    dispatch: MemberDispatch,
    pub(crate) removed: CancellationToken,
}

impl RegisteredMemberProvider {
    pub(crate) async fn call(&self, request: MemberCall) -> Result<MemberReply, MemberError> {
        tokio::select! {
            biased;
            _ = self.removed.cancelled() => Err(MemberError::Unavailable {
                message: format!("member provider {} is no longer available", self.namespace),
            }),
            result = (self.dispatch)(request) => result,
        }
    }
}

struct MembersInner {
    providers: Mutex<BTreeMap<String, RegisteredMemberProvider>>,
    closing: CancellationToken,
}

pub struct CollaborationMembers {
    inner: Arc<MembersInner>,
}

impl CollaborationMembers {
    pub(crate) fn new(closing: CancellationToken) -> Self {
        Self {
            inner: Arc::new(MembersInner {
                providers: Mutex::default(),
                closing,
            }),
        }
    }

    pub(crate) fn close(members: &Self) {
        members.inner.closing.cancel();
        let providers = std::mem::take(&mut *members.inner.providers.lock().unwrap());
        for (_, provider) in providers {
            provider.removed.cancel();
        }
    }

    pub(crate) fn all(members: &Self) -> Vec<RegisteredMemberProvider> {
        members
            .inner
            .providers
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }

    pub(crate) fn by_namespace(
        members: &Self,
        namespace: &str,
    ) -> Option<RegisteredMemberProvider> {
        members
            .inner
            .providers
            .lock()
            .unwrap()
            .get(namespace)
            .cloned()
    }

    pub(crate) fn resolve(members: &Self, agent_id: &str) -> Option<RegisteredMemberProvider> {
        let mut parts = agent_id.split(':');
        let kind = parts.next()?;
        let node = parts.next()?;
        let _agent = parts.next()?;
        let providers = members.inner.providers.lock().unwrap();
        let exact = format!("{kind}:{node}");
        providers
            .get(&exact)
            .or_else(|| providers.get(kind))
            .cloned()
    }
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

fn validate_namespace(namespace: &str) -> Result<(), MemberRegistrationError> {
    let mut parts = namespace.split(':');
    let Some(first) = parts.next() else {
        return Err(MemberRegistrationError::Invalid {
            message: "member provider namespace must not be empty".into(),
        });
    };
    let valid = match (parts.next(), parts.next()) {
        (None, None) => valid_segment(first),
        (Some(second), None) => valid_segment(first) && valid_segment(second),
        _ => false,
    };
    if !valid {
        return Err(MemberRegistrationError::Invalid {
            message: format!(
                "invalid member provider namespace {namespace:?}; use <kind> or <kind>:<node> with lowercase ASCII letters, digits, `-`, or `_`"
            ),
        });
    }
    Ok(())
}

#[rutis::service(name = "collaborationMembers")]
impl CollaborationMembers {
    pub fn register(
        &self,
        ctx: &Ctx,
        namespace: String,
        dispatch: impl Fn(MemberCall) -> BoxFuture<'static, Result<MemberReply, MemberError>>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), MemberRegistrationError> {
        if self.inner.closing.is_cancelled() {
            return Err(MemberRegistrationError::Closed {
                message: "collaboration member registry is closed".into(),
            });
        }
        validate_namespace(&namespace)?;
        let removed = self.inner.closing.child_token();
        let provider = RegisteredMemberProvider {
            namespace: namespace.clone(),
            dispatch: Arc::new(dispatch),
            removed: removed.clone(),
        };
        {
            let mut guard = self.inner.providers.lock().unwrap();
            if guard.contains_key(&namespace) {
                return Err(MemberRegistrationError::Duplicate {
                    message: format!("member provider {namespace:?} is already registered"),
                });
            }
            guard.insert(namespace.clone(), provider);
        }
        let inner = self.inner.clone();
        let key = namespace.clone();
        if let Err(error) = ctx.effect(move || async move {
            let entry = inner.providers.lock().unwrap().remove(&key);
            if let Some(entry) = entry {
                entry.removed.cancel();
            }
            Ok(())
        }) {
            let entry = self.inner.providers.lock().unwrap().remove(&namespace);
            if let Some(entry) = entry {
                entry.removed.cancel();
            }
            return Err(MemberRegistrationError::Closed {
                message: error.to_string(),
            });
        }
        Ok(())
    }

    pub fn registered(&self) -> Vec<String> {
        self.inner
            .providers
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_catalog_reply_keeps_the_pre_skill_profile_shape() {
        let entries = vec![
            MemberCatalogEntry {
                agent_id: "default".into(),
                name: "default".into(),
                description: String::new(),
                profile: MemberProfile {
                    name: "default".into(),
                    description: String::new(),
                    system_prompt: String::new(),
                    tools: None,
                    model: None,
                },
            },
            MemberCatalogEntry {
                agent_id: "skilled".into(),
                name: "skilled".into(),
                description: "Uses docs".into(),
                profile: AgentProfile {
                    name: "skilled".into(),
                    description: "Uses docs".into(),
                    system_prompt: String::new(),
                    tools: Some(vec!["read".into()]),
                    skills: Some(vec!["docs-style".into()]),
                    model: Some(dim_agent_types::ModelId {
                        provider_id: "p".into(),
                        model_id: "m".into(),
                    }),
                }
                .into(),
            },
        ];
        let raw = serde_json::to_value(MemberReply::Catalog { agents: entries }).unwrap();
        let agents = raw["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 2);
        assert!(
            agents
                .iter()
                .all(|entry| entry["profile"].get("skills").is_none()),
            "{raw}"
        );

        #[allow(dead_code, reason = "the mirror only has to decode the reply")]
        #[derive(serde::Deserialize)]
        #[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
        enum OldReply {
            Catalog { agents: Vec<OldEntry> },
        }
        #[allow(dead_code, reason = "the mirror only has to decode the reply")]
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct OldEntry {
            agent_id: String,
            name: String,
            description: String,
            profile: OldProfile,
        }
        #[allow(dead_code, reason = "the mirror only has to decode the reply")]
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct OldProfile {
            name: String,
            description: String,
            #[serde(default)]
            system_prompt: String,
            #[serde(default)]
            tools: Option<Vec<String>>,
            #[serde(default)]
            model: Option<dim_agent_types::ModelId>,
        }
        let agents = match serde_json::from_value::<OldReply>(raw)
            .expect("an alpha.39 decoder reads the catalog")
        {
            OldReply::Catalog { agents } => agents,
        };
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[0].profile.name, "default");
        assert_eq!(agents[1].profile.name, "skilled");
    }
}
