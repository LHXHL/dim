use crate::{
    methods::ManagementMethods,
    protocol::{Empty, canonical_cwd},
    settings::{Settings, SettingsError, SettingsFaceError, SettingsScope, SourceDeclaration},
    storage::SessionStore,
};
use dim_agent_capabilities::{
    file_storage::FileStorage,
    host_platform::{HostPlatform, is_protected_product_home_grant_write},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, params, reply},
    permission::PermissionRules,
    permission::session_grants::{
        GrantRemovalTargets, resolve_grant_path_with_home, resolve_grant_removal_targets,
        select_grant_removal_target,
    },
};
use dim_agent_runtime::{AgentBuilder, Names};
use dim_agent_types::{
    COMMAND_SEPARATORS, CommandRule,
    grant::{GrantKind, GrantMode, WorkspaceGrant},
};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PermissionSettings {
    #[serde(default)]
    command_rules: Vec<CommandRule>,
}
const SOURCE: &str = "permission";

impl PermissionSettings {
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

fn check_permission_settings(value: &serde_json::Value) -> Result<(), &'static str> {
    let settings: PermissionSettings =
        serde_json::from_value(value.clone()).map_err(|_| "invalid permission settings")?;
    settings
        .validate()
        .map_err(|error| error.reason().unwrap_or("invalid permission settings"))
}

fn permission_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "permission.json".into(),
        project_file: None,
        schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "commandRules": {
                    "type": "array",
                    "default": []
                }
            }
        }),
        user_only: Vec::new(),
    }
}

pub fn install(builder: &mut AgentBuilder) {
    crate::register_names(builder.catalog_mut());
    builder.require_feature(
        dim_agent_runtime::Feature::new("PermissionRulesSession")
            .session("PermissionRulesSession", |names| {
                Ok(Box::new(PermissionRulesSession::new(names)?))
            }),
    );
}

struct PermissionRulesSession {
    settings: Key<Settings>,
    rules: Key<PermissionRules>,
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
            let rules = Arc::new(PermissionRules::from_settings(settings, SOURCE.into()));
            ctx.provide_at(self.rules.clone(), rules)?;
            Ok(Effect::Done)
        })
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
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListWorkspaceGrants {
    #[serde(default)]
    workspace_root: Option<String>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceGrantsView {
    grants: Vec<WorkspaceGrant>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddWorkspaceGrant {
    workspace_root: String,
    path: String,
    kind: GrantKind,
    mode: GrantMode,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveWorkspaceGrant {
    workspace_root: String,
    path: String,
}

fn error(error: SettingsFaceError) -> RpcError {
    let kind = match &error {
        SettingsFaceError::Closed => return RpcError::reloading(),
        SettingsFaceError::Cancelled => "operation_interrupted",
        SettingsFaceError::Conflict => "permission_rules_conflict",
        _ => "permission_rules_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

fn workspace_grant_error(error: dim_agent_runtime::AgentError) -> RpcError {
    RpcError::app(-32000, "workspace_grants_failed", error.to_string())
}

async fn resolve_workspace_root_relaxed(raw: String) -> Result<PathBuf, RpcError> {
    let path = PathBuf::from(&raw);
    if !path.is_absolute() {
        return Err(RpcError::invalid(
            "workspaceRoot must be an absolute directory",
        ));
    }
    tokio::task::spawn_blocking(move || {
        dim_agent_capabilities::host_platform::canonical_prefix(path.clone()).unwrap_or(path)
    })
    .await
    .map_err(|error| {
        RpcError::app(
            -32000,
            "workspace_grants_failed",
            format!("workspace root task failed: {error}"),
        )
    })
}

async fn resolve_workspace_grant_target(
    workspace_root: &std::path::Path,
    files: Option<&FileStorage>,
    path: String,
) -> Result<PathBuf, RpcError> {
    let root = workspace_root.to_path_buf();
    let effective_home = match files {
        Some(storage) => {
            Some(dim_agent_capabilities::file_storage::effective_resolution_home(storage).await)
        }
        None => None,
    };
    tokio::task::spawn_blocking(move || {
        resolve_grant_path_with_home(&root, effective_home.as_deref(), &path)
    })
    .await
    .map_err(|error| {
        RpcError::app(
            -32000,
            "workspace_grants_failed",
            format!("grant path task failed: {error}"),
        )
    })?
    .map_err(RpcError::invalid)
}

async fn resolve_workspace_grant_removal_targets(
    workspace_root: &std::path::Path,
    files: Option<&FileStorage>,
    path: String,
) -> Result<GrantRemovalTargets, RpcError> {
    let root = workspace_root.to_path_buf();
    let effective_home = match files {
        Some(storage) => {
            Some(dim_agent_capabilities::file_storage::effective_resolution_home(storage).await)
        }
        None => None,
    };
    tokio::task::spawn_blocking(move || {
        resolve_grant_removal_targets(&root, effective_home.as_deref(), &path)
    })
    .await
    .map_err(|error| {
        RpcError::app(
            -32000,
            "workspace_grants_failed",
            format!("grant path task failed: {error}"),
        )
    })?
    .map_err(RpcError::invalid)
}

pub struct PermissionRulesPlugin {
    settings: Key<Settings>,
    methods: Key<ManagementMethods>,
    store: Option<Key<SessionStore>>,
    platform: Option<Key<HostPlatform>>,
}
impl PermissionRulesPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Self::with_workspace_grants(names, false)
    }

    pub fn with_workspace_grants(names: &Names<'_>, workspace_grants: bool) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            methods: names.key()?,
            store: workspace_grants.then(|| names.key()).transpose()?,
            platform: workspace_grants.then(|| names.key()).transpose()?,
        })
    }
}
impl DynPlugin for PermissionRulesPlugin {
    fn name(&self) -> &str {
        "PermissionRules"
    }
    fn injects(&self) -> Vec<TypeKey> {
        let mut keys = vec![self.settings.erase(), self.methods.erase()];
        if let Some(store) = &self.store {
            keys.push(store.erase());
        }
        if let Some(platform) = &self.platform {
            keys.push(platform.erase());
        }
        keys
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let methods = ctx.require_at(&self.methods)?;
            crate::settings::register_private_checked(
                &settings,
                ctx,
                permission_declaration(),
                check_permission_settings,
            )?;
            ManagementMethods::register_handler(
                &methods,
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
                                let snapshot = crate::settings::read_private(
                                    &settings,
                                    SOURCE,
                                    SettingsScope::User,
                                    &stopping,
                                )
                                .await
                                .map_err(SettingsFaceError::from)
                                .map_err(error)?;
                                let document: PermissionSettings =
                                    serde_json::from_value(snapshot.document).map_err(|err| {
                                        RpcError::app(
                                            -32000,
                                            "permission_rules_failed",
                                            err.to_string(),
                                        )
                                    })?;
                                reply(RulesView {
                                    revision: snapshot.revision,
                                    command_rules: document.command_rules,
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
                                let value = serde_json::to_value(&document).map_err(|err| {
                                    RpcError::app(
                                        -32000,
                                        "permission_rules_failed",
                                        err.to_string(),
                                    )
                                })?;
                                let snapshot = crate::settings::replace_private(
                                    &settings,
                                    SOURCE,
                                    SettingsScope::User,
                                    &p.expected_revision,
                                    value,
                                    &stopping,
                                )
                                .await
                                .map_err(SettingsFaceError::from)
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
            if let (Some(store_key), Some(platform_key)) = (&self.store, &self.platform) {
                let store = ctx.require_at(store_key)?;
                let platform = ctx.require_at(platform_key)?;
                let files = ctx.get::<FileStorage>();
                let root_ctx = ctx.root_ctx().clone();
                ManagementMethods::register_handler(
                    &methods,
                    ctx,
                    "workspace.grants",
                    [
                        ("workspace.grants.list", false),
                        ("workspace.grants.add", true),
                        ("workspace.grants.remove", true),
                    ]
                    .into_iter()
                    .map(|(name, writes)| MethodDecl::new(name, writes, Interruption::Report))
                    .collect(),
                    Arc::new(move |call, _, _| {
                        let MethodCall {
                            method,
                            params: value,
                            ..
                        } = call;
                        let store = store.clone();
                        let platform = platform.clone();
                        let files = files.clone();
                        let root_ctx = root_ctx.clone();
                        Box::pin(async move {
                            match method.as_str() {
                                "workspace.grants.list" => {
                                    let p: ListWorkspaceGrants = params(value)?;
                                    let root = match p.workspace_root {
                                        Some(raw) => {
                                            Some(resolve_workspace_root_relaxed(raw).await?)
                                        }
                                        None => None,
                                    };
                                    let grants = store
                                        .workspace_grants(root)
                                        .await
                                        .map_err(workspace_grant_error)?;
                                    reply(WorkspaceGrantsView { grants })
                                }
                                "workspace.grants.add" => {
                                    let p: AddWorkspaceGrant = params(value)?;
                                    let workspace_root = canonical_cwd(&p.workspace_root).await?;
                                    let path = resolve_workspace_grant_target(
                                        &workspace_root,
                                        files.as_deref(),
                                        p.path,
                                    )
                                    .await?;
                                    if p.mode == GrantMode::Write {
                                        let info = platform.info().await.map_err(|error| {
                                            RpcError::app(
                                                -32000,
                                                "workspace_grants_failed",
                                                error.to_string(),
                                            )
                                        })?;
                                        let homes = &info.protected_product_homes;
                                        if is_protected_product_home_grant_write(homes, &path) {
                                            return Err(RpcError::invalid(
                                                "Write grants cannot target Dim's product home directory",
                                            ));
                                        }
                                    }
                                    store
                                        .add_workspace_grant(workspace_root, path, p.kind, p.mode)
                                        .await
                                        .map_err(workspace_grant_error)?;
                                    reply(Empty {})
                                }
                                "workspace.grants.remove" => {
                                    let p: RemoveWorkspaceGrant = params(value)?;
                                    let workspace_root =
                                        resolve_workspace_root_relaxed(p.workspace_root).await?;
                                    let targets = resolve_workspace_grant_removal_targets(
                                        &workspace_root,
                                        files.as_deref(),
                                        p.path,
                                    )
                                    .await?;
                                    let existing = store
                                        .workspace_grants(Some(workspace_root.clone()))
                                        .await
                                        .map_err(workspace_grant_error)?;
                                    let target = match targets {
                                        GrantRemovalTargets::Direct(path) => Some(path),
                                        targets @ GrantRemovalTargets::Tilde { .. } => {
                                            select_grant_removal_target(
                                                targets,
                                                existing.iter().map(|grant| grant.path.as_path()),
                                            )
                                            .map_err(RpcError::invalid)?
                                        }
                                    };
                                    if let Some(path) = target {
                                        let removed_write = existing.iter().any(|grant| {
                                            grant.path == path && grant.mode == GrantMode::Write
                                        });
                                        store
                                            .remove_workspace_grant(workspace_root, path.clone())
                                            .await
                                            .map_err(workspace_grant_error)?;
                                        if removed_write {
                                            use super::session_grants::cleanup_revoked_write_grant;
                                            let directory =
                                                root_ctx.get::<crate::agents::AgentDirectory>();
                                            cleanup_revoked_write_grant(
                                                &store,
                                                &platform,
                                                directory.as_deref(),
                                                path,
                                            )
                                            .await;
                                        }
                                    }
                                    reply(Empty {})
                                }
                                _ => unreachable!("registered workspace grants method"),
                            }
                        })
                    }),
                )?;
            }
            Ok(Effect::Done)
        })
    }
}
