//! The user's command rules: the `permission` Settings source, its management
//! methods, and the Session binding of Permission's `ReadCommandRules` port.
use crate::{
    methods::ManagementMethods,
    protocol::Empty,
    settings::{BusinessDocument, Settings, SettingsError, SettingsScope},
};
use dim_agent_capabilities::{
    host::{HostError, HostFuture},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, params, reply},
    permission::ReadCommandRules,
};
use dim_agent_runtime::{AgentBuilder, Names};
use dim_agent_types::{COMMAND_SEPARATORS, CommandRule};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// User scope only: no project file can grant itself a rule.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PermissionSettings {
    #[serde(default)]
    command_rules: Vec<CommandRule>,
}
impl BusinessDocument for PermissionSettings {
    const NAMESPACE: &'static str = "permission";
    const USER_FILE: &'static str = "permission.json";
    fn validate(&self) -> crate::settings::Result<()> {
        for rule in &self.command_rules {
            if rule.command.split_whitespace().next().is_none() {
                return Err(SettingsError::Invalid("empty command rule"));
            }
            if rule.command.contains(COMMAND_SEPARATORS) {
                return Err(SettingsError::Invalid(
                    "command rule contains a shell separator",
                ));
            }
        }
        Ok(())
    }
}

/// Registers the Session part; the host registers `PermissionRulesPlugin`
/// with its Settings.
pub fn install(builder: &mut AgentBuilder) {
    crate::register_names(builder.catalog_mut());
    builder.require_feature(
        dim_agent_runtime::Feature::new("PermissionRulesSession")
            .session("PermissionRulesSession", |names| {
                Ok(Box::new(PermissionRulesSession::new(names)?))
            }),
    );
}

/// Reads the user source on each call; nothing is cached.
struct SettingsRules(Arc<Settings>);
impl ReadCommandRules for SettingsRules {
    fn rules(&self, cancel: CancellationToken) -> HostFuture<'_, Vec<CommandRule>> {
        Box::pin(async move {
            match crate::settings::read_typed::<PermissionSettings>(
                &self.0,
                SettingsScope::User,
                &cancel,
            )
            .await
            {
                Ok(snapshot) => Ok(snapshot.document.command_rules),
                Err(SettingsError::Cancelled) => {
                    Err(HostError::Cancelled("command rules read cancelled".into()))
                }
                Err(error) => Err(HostError::failed(error.to_string())),
            }
        })
    }
}

/// The Session part: registers the `ReadCommandRules` value the Permission
/// decision reads, until this generation unloads.
struct PermissionRulesSession {
    settings: Key<Settings>,
    rules: Key<dyn ReadCommandRules>,
}
impl PermissionRulesSession {
    fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            settings: names.key()?,
            rules: names.key()?,
        })
    }
}
impl DynPlugin for PermissionRulesSession {
    fn name(&self) -> &str {
        "PermissionRulesSession"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let rules: Arc<dyn ReadCommandRules> = Arc::new(SettingsRules(settings));
            ctx.provide_at(self.rules.clone(), rules)?;
            Ok(Effect::Done)
        })
    }
}

/// The `permissionRules` value: the user's command rules as the Permission
/// decision and a session part read them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rules {
    pub rules: Vec<CommandRule>,
}

/// What `permissionRules` fails with: `{code, message}`.
#[derive(Debug, serde::Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PermissionRulesError {
    #[error("{message}")]
    Failed { message: String },
    #[error("{message}")]
    Cancelled { message: String },
}

impl dim_agent_runtime::PublicService for SettingsRules {}

#[rutis::service(name = "permissionRules")]
impl SettingsRules {
    /// The user's command rules in force now.
    pub async fn rules(
        &self,
        _cancelled: dim_agent_capabilities::host::CancelledFn,
    ) -> std::result::Result<Rules, PermissionRulesError> {
        let cancel = CancellationToken::new();
        permission_rules_read(&self.0, &cancel)
            .await
            .map(|rules| Rules { rules })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetRules {
    expected_revision: String,
    command_rules: Vec<CommandRule>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RulesView {
    revision: String,
    command_rules: Vec<CommandRule>,
}
#[derive(Serialize)]
struct Revision {
    revision: String,
}

fn error(error: SettingsError) -> RpcError {
    let kind = match &error {
        SettingsError::Closed => return RpcError::reloading(),
        SettingsError::Cancelled => "operation_interrupted",
        SettingsError::Conflict => "permission_rules_conflict",
        _ => "permission_rules_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

/// Process owner of the `permission` source and its management methods.
pub struct PermissionRulesPlugin {
    settings: Key<Settings>,
    methods: Key<ManagementMethods>,
}
impl PermissionRulesPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for PermissionRulesPlugin {
    fn name(&self) -> &str {
        "PermissionRules"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let methods = ctx.require_at(&self.methods)?;
            crate::settings::register_typed::<PermissionSettings>(&settings, ctx)?;
            methods.register(
                ctx,
                "permission",
                ["permission.rules", "permission.set_rules"]
                    .into_iter()
                    .map(|name| {
                        MethodDecl::new(name, name != "permission.rules", Interruption::Report)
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
                            "permission.rules" => {
                                let _: Empty = params(value)?;
                                let snapshot = crate::settings::read_typed::<PermissionSettings>(
                                    &settings,
                                    SettingsScope::User,
                                    &stopping,
                                )
                                .await
                                .map_err(error)?;
                                reply(RulesView {
                                    revision: snapshot.revision,
                                    command_rules: snapshot.document.command_rules,
                                })
                            }
                            "permission.set_rules" => {
                                let p: SetRules = params(value)?;
                                let document = PermissionSettings {
                                    command_rules: p.command_rules,
                                };
                                if let Err(SettingsError::Invalid(reason)) = document.validate() {
                                    return Err(RpcError::invalid(reason));
                                }
                                let snapshot = crate::settings::replace_typed(
                                    &settings,
                                    SettingsScope::User,
                                    &p.expected_revision,
                                    document,
                                    &stopping,
                                )
                                .await
                                .map_err(error)?;
                                reply(Revision {
                                    revision: snapshot.revision,
                                })
                            }
                            _ => unreachable!("registered permission management method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

/// One Settings read of the rules, as the service block and the Session port
/// both answer it.
async fn permission_rules_read(
    settings: &crate::settings::Settings,
    cancel: &CancellationToken,
) -> std::result::Result<Vec<CommandRule>, PermissionRulesError> {
    use crate::settings::{SettingsError, SettingsScope};
    match crate::settings::read_typed::<PermissionSettings>(settings, SettingsScope::User, cancel)
        .await
    {
        Ok(snapshot) => Ok(snapshot.document.command_rules),
        Err(SettingsError::Cancelled) => Err(PermissionRulesError::Cancelled {
            message: "command rules read cancelled".into(),
        }),
        Err(error) => Err(PermissionRulesError::Failed {
            message: error.to_string(),
        }),
    }
}
