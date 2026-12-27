use crate::{
    methods::ManagementMethods,
    protocol::Empty,
    settings::{Settings, SettingsError, SettingsFaceError, SettingsScope, SourceDeclaration},
};
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::Names;
use dim_agent_types::ModelId;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Deserializer, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum ModelPolicy {
    Agent {},
    Inherit {},
    Fixed {
        #[serde(deserialize_with = "closed_model")]
        model: ModelId,
    },
}
impl Default for ModelPolicy {
    fn default() -> Self {
        Self::Agent {}
    }
}
const SOURCE: &str = "collaboration";

impl ModelPolicy {
    fn validate(&self) -> crate::settings::Result<()> {
        match self {
            Self::Fixed { model } if model.provider_id.is_empty() || model.model_id.is_empty() => {
                Err(SettingsError::Invalid("empty fixed model id"))
            }
            _ => Ok(()),
        }
    }
}

fn check_policy(value: &serde_json::Value) -> Result<(), &'static str> {
    let policy: ModelPolicy =
        serde_json::from_value(value.clone()).map_err(|_| "invalid collaboration model policy")?;
    policy.validate().map_err(|error| {
        error
            .reason()
            .unwrap_or("invalid collaboration model policy")
    })
}

fn policy_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "collaboration.json".into(),
        project_file: None,
        schema: serde_json::json!({
            "type": "object",
            "required": ["mode"],
            "properties": {
                "mode": {
                    "type": "string",
                    "enum": ["agent", "inherit", "fixed"],
                    "default": "agent"
                }
            }
        }),
        user_only: Vec::new(),
    }
}

fn closed_model<'de, D: Deserializer<'de>>(deserializer: D) -> Result<ModelId, D::Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Closed {
        provider_id: String,
        model_id: String,
    }
    let Closed {
        provider_id,
        model_id,
    } = Closed::deserialize(deserializer)?;
    Ok(ModelId {
        provider_id,
        model_id,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetPolicy {
    expected_revision: String,
    policy: ModelPolicy,
}
#[derive(Serialize)]
struct PolicyView {
    revision: String,
    policy: ModelPolicy,
}
#[derive(Serialize)]
struct Revision {
    revision: String,
}

fn error(error: SettingsFaceError) -> RpcError {
    let kind = match &error {
        SettingsFaceError::Closed => return RpcError::reloading(),
        SettingsFaceError::Cancelled => "operation_interrupted",
        SettingsFaceError::Conflict => "collaboration_model_policy_conflict",
        _ => "collaboration_model_policy_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

pub struct CollaborationModelPolicyPlugin {
    settings: Key<Settings>,
    methods: Key<ManagementMethods>,
}
impl CollaborationModelPolicyPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for CollaborationModelPolicyPlugin {
    fn name(&self) -> &str {
        "CollaborationModelPolicy"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let methods = ctx.require_at(&self.methods)?;
            crate::settings::register_private_checked(
                &settings,
                ctx,
                policy_declaration(),
                check_policy,
            )?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "collaboration",
                [
                    "collaboration.model_policy",
                    "collaboration.set_model_policy",
                ]
                .into_iter()
                .map(|name| {
                    MethodDecl::new(
                        name,
                        name != "collaboration.model_policy",
                        Interruption::Report,
                    )
                })
                .collect(),
                Arc::new(move |call, stopping, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let settings = settings.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "collaboration.model_policy" => {
                                let _: Empty = params(value)?;
                                let snapshot = crate::settings::read_private(
                                    &settings,
                                    SOURCE,
                                    SettingsScope::User,
                                    &stopping,
                                )
                                .await
                                .map_err(SettingsFaceError::from)
                                .map_err(error)?;
                                let policy: ModelPolicy = serde_json::from_value(snapshot.document)
                                    .map_err(|err| {
                                        RpcError::app(
                                            -32000,
                                            "collaboration_model_policy_failed",
                                            err.to_string(),
                                        )
                                    })?;
                                reply(PolicyView {
                                    revision: snapshot.revision,
                                    policy,
                                })
                            }
                            "collaboration.set_model_policy" => {
                                let p: SetPolicy = params(value)?;
                                if let Err(SettingsError::Invalid(reason)) = p.policy.validate() {
                                    return Err(RpcError::invalid(reason));
                                }
                                let document = serde_json::to_value(&p.policy).map_err(|err| {
                                    RpcError::app(
                                        -32000,
                                        "collaboration_model_policy_failed",
                                        err.to_string(),
                                    )
                                })?;
                                let snapshot = crate::settings::replace_private(
                                    &settings,
                                    SOURCE,
                                    SettingsScope::User,
                                    &p.expected_revision,
                                    document,
                                    &stopping,
                                )
                                .await
                                .map_err(SettingsFaceError::from)
                                .map_err(error)?;
                                reply(Revision {
                                    revision: snapshot.revision,
                                })
                            }
                            _ => unreachable!("registered collaboration management method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
