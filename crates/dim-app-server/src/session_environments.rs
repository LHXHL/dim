use std::sync::Arc;

use dim_agent_capabilities::environment::{
    EnvironmentManifest, MountTarget, SERVICE_FS_HOST, SERVICE_HOST_PLATFORM, SessionEnvError,
    SessionEnvironments, SessionEnvironmentsState,
};
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params,
};
use dim_agent_capabilities::prompt_sources;
use dim_agent_capabilities::session_broadcast::{SessionNotice, notify};
use dim_agent_capabilities::timeline_tree::TimelineTree;
use dim_agent_runtime::{LineCall, Names, SessionLifecycle, SessionScope};
use dim_agent_types::ROOT_BRANCH_ID;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::e2b_environment::E2bEnvironments;
use crate::environment::ExecutionEnvironments;
use crate::storage::SessionStore;

pub(crate) const NAMESPACE: &str = "session.env";
const UNAVAILABLE: &str = "environments_unavailable";
const FAILED: &str = "environments_failed";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEnvView {
    pub target: MountTarget,
    pub cwd: String,
    pub online: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<EnvironmentManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEnvironmentsReply {
    pub envs: Vec<SessionEnvView>,
    pub default_env: MountTarget,
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<&'static str>,
}

pub(crate) struct SessionEnvironmentsPlugin {
    tree: Key<TimelineTree>,
    scope: Key<SessionScope>,
    lifecycle: Key<SessionLifecycle>,
    environments: Key<SessionEnvironments>,
    methods: Key<SessionMethods>,
    store: Option<Key<SessionStore>>,
}

impl SessionEnvironmentsPlugin {
    pub(crate) fn new(names: &Names<'_>, stored: bool) -> Result<Self, Error> {
        Ok(Self {
            tree: names.key()?,
            scope: names.key()?,
            lifecycle: names.key()?,
            environments: names.key()?,
            methods: names.key()?,
            store: stored.then(|| names.key()).transpose()?,
        })
    }
}

struct EnvHandler {
    tree: Arc<TimelineTree>,
    scope: Arc<SessionScope>,
    ctx: Ctx,
    key: Key<SessionEnvironments>,
    gate: tokio::sync::Mutex<()>,
    store: Option<Arc<SessionStore>>,
}

impl EnvHandler {
    fn cell(&self) -> Result<Arc<SessionEnvironments>, RpcError> {
        if self.ctx.cancellation_token().is_cancelled() {
            return Err(RpcError::closed());
        }
        self.ctx.get_at(&self.key).ok_or_else(|| {
            RpcError::app(
                -32000,
                UNAVAILABLE,
                "This Session's execution environments are unavailable",
            )
        })
    }

    fn registry(&self) -> Option<Arc<ExecutionEnvironments>> {
        self.ctx.root_ctx().get::<ExecutionEnvironments>()
    }

    fn e2b(&self) -> Option<Arc<E2bEnvironments>> {
        self.ctx.root_ctx().get::<E2bEnvironments>()
    }

    async fn render(
        &self,
        snapshot: SessionEnvironmentsState,
        outcome: Option<&'static str>,
    ) -> SessionEnvironmentsReply {
        let registry = self.registry();
        let mut envs = Vec::with_capacity(snapshot.envs.len());
        for (raw_target, entry) in snapshot.envs {
            let Ok(target) = MountTarget::parse(&raw_target) else {
                continue;
            };
            let (online, manifest) = match &registry {
                Some(registry) => {
                    let services = registry.available_services(&target);
                    let ready = services.iter().any(|name| name == SERVICE_FS_HOST)
                        && services.iter().any(|name| name == SERVICE_HOST_PLATFORM);
                    let manifest = if ready {
                        registry.describe(&target).await.ok()
                    } else {
                        None
                    };
                    (ready, manifest)
                }
                None => (target.is_local(), None),
            };
            envs.push(SessionEnvView {
                target,
                cwd: entry.cwd,
                online,
                manifest,
            });
        }
        let default_env = MountTarget::parse(&snapshot.default_env).unwrap_or(MountTarget::Local);
        SessionEnvironmentsReply {
            envs,
            default_env,
            version: snapshot.version,
            outcome,
        }
    }

    async fn get(&self) -> Result<Value, RpcError> {
        let cell = self.cell()?;
        let reply = self.render(cell.get(), None).await;
        serialize_reply(&reply)
    }

    async fn adopt_all(&self, cancel: &CancellationToken) -> Result<&'static str, RpcError> {
        let adoption = adopt_environments(&self.scope, ROOT_BRANCH_ID);
        let outcome = tokio::select! {
            result = adoption => crate::connection::configuration_outcome(result?)?,
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        };
        for info in self.tree.directory().lines {
            if info.info.id == ROOT_BRANCH_ID {
                continue;
            }
            let adoption = adopt_environments(&self.scope, &info.info.id);
            let result = tokio::select! {
                result = adoption => result,
                _ = cancel.cancelled() => return Err(RpcError::interrupted()),
            };
            if let Err(error) = result {
                tracing::warn!(
                    error = ?error,
                    branch = %info.info.id,
                    "session environments were not adopted on a loaded branch"
                );
            }
        }
        Ok(outcome)
    }

    fn broadcast(&self, session_id: &str, reply: &SessionEnvironmentsReply) {
        notify(
            &self.ctx,
            session_id,
            SessionNotice {
                source: "SessionEnvironments".into(),
                kind: "environments".into(),
                data: serde_json::to_value(reply).expect("session environments reply is JSON"),
            },
        );
    }

    async fn attach(&self, value: Value, cancel: CancellationToken) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Params {
            session_id: String,
            target: String,
            #[serde(default)]
            cwd: Option<String>,
            #[serde(default)]
            make_default: bool,
            #[serde(default)]
            owner: bool,
        }
        let Params {
            session_id,
            target,
            cwd,
            make_default,
            owner,
        } = params(value)?;
        let target =
            MountTarget::parse(&target).map_err(|error| RpcError::invalid(error.to_string()))?;
        let resolved_cwd = match cwd.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            Some(path) if target.is_local() => crate::protocol::session_cwd(path).await?,
            Some(path) => path.to_owned(),
            None if target.is_local() => {
                let config = self
                    .scope
                    .describe()
                    .map_err(|error| RpcError::app(-32000, FAILED, error.to_string()))?
                    .config;
                crate::protocol::session_cwd(&config.cwd)
                    .await
                    .map_err(|_| {
                        RpcError::invalid(
                            "cwd must be provided when attaching the local environment",
                        )
                    })?
            }
            None => {
                let registry = self.registry().ok_or_else(|| {
                    RpcError::app(-32000, UNAVAILABLE, "Execution environments unavailable")
                })?;
                let manifest = registry.describe(&target).await.map_err(|_| {
                    RpcError::app(
                        -32000,
                        "env_offline",
                        format!(
                            "Environment `{target}` is offline; provide cwd or connect it first"
                        ),
                    )
                })?;
                if let Some(first) = manifest
                    .roots
                    .first()
                    .map(|value| value.trim())
                    .filter(|value| !value.is_empty())
                {
                    first.to_owned()
                } else if !manifest.home.trim().is_empty() {
                    manifest.home
                } else {
                    "/".to_owned()
                }
            }
        };

        let cell = self.cell()?;
        let _guard = tokio::select! {
            guard = self.gate.lock() => guard,
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        };

        let current = cell.get();
        let mut envs = current.envs;
        envs.insert(
            target.as_str().to_owned(),
            dim_agent_runtime::SessionEnvEntry {
                cwd: resolved_cwd.clone(),
            },
        );
        let default_env = if make_default {
            target.as_str().to_owned()
        } else {
            current.default_env
        };
        let persisted = dim_agent_runtime::SessionEnvironmentsConfig { envs, default_env };
        if let Some(store) = self.store.as_deref() {
            store
                .set_session_environments(&session_id, Some(persisted.clone()))
                .await
                .map_err(|error| RpcError::app(-32000, FAILED, error.to_string()))?;
        }
        let updated = cell.set(persisted).map_err(map_env_error)?;
        if owner && let Some(e2b) = self.e2b() {
            e2b.bind_owner_session(&target, session_id.clone());
        }
        let outcome = self.adopt_all(&cancel).await?;
        let reply = self.render(updated, Some(outcome)).await;
        self.broadcast(&session_id, &reply);
        serialize_reply(&reply)
    }

    async fn set_default(
        &self,
        value: Value,
        cancel: CancellationToken,
    ) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Params {
            session_id: String,
            target: String,
        }
        let Params { session_id, target } = params(value)?;
        let target =
            MountTarget::parse(&target).map_err(|error| RpcError::invalid(error.to_string()))?;

        let cell = self.cell()?;
        let _guard = tokio::select! {
            guard = self.gate.lock() => guard,
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        };

        let current = cell.get();
        if !current.envs.contains_key(target.as_str()) {
            return Err(map_env_error(SessionEnvError::NotAllowed {
                target: target.as_str().to_owned(),
            }));
        }
        let persisted = dim_agent_runtime::SessionEnvironmentsConfig {
            envs: current.envs,
            default_env: target.as_str().to_owned(),
        };
        if let Some(store) = self.store.as_deref() {
            store
                .set_session_environments(&session_id, Some(persisted.clone()))
                .await
                .map_err(|error| RpcError::app(-32000, FAILED, error.to_string()))?;
        }
        let updated = cell.set(persisted).map_err(map_env_error)?;
        let outcome = self.adopt_all(&cancel).await?;
        let reply = self.render(updated, Some(outcome)).await;
        self.broadcast(&session_id, &reply);
        serialize_reply(&reply)
    }

    async fn detach(&self, value: Value, cancel: CancellationToken) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Params {
            session_id: String,
            target: String,
        }
        let Params { session_id, target } = params(value)?;
        let target =
            MountTarget::parse(&target).map_err(|error| RpcError::invalid(error.to_string()))?;

        let cell = self.cell()?;
        let _guard = tokio::select! {
            guard = self.gate.lock() => guard,
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        };

        let current = cell.get();
        if !current.envs.contains_key(target.as_str()) {
            return Err(map_env_error(SessionEnvError::NotAllowed {
                target: target.as_str().to_owned(),
            }));
        }
        if current.envs.len() <= 1 {
            return Err(map_env_error(SessionEnvError::LastEnvironment));
        }
        let mut envs = current.envs;
        envs.remove(target.as_str());
        let default_env = if current.default_env == target.as_str() {
            envs.keys()
                .next()
                .cloned()
                .expect("remaining environment exists")
        } else {
            current.default_env
        };
        let persisted = dim_agent_runtime::SessionEnvironmentsConfig { envs, default_env };
        if let Some(store) = self.store.as_deref() {
            store
                .set_session_environments(&session_id, Some(persisted.clone()))
                .await
                .map_err(|error| RpcError::app(-32000, FAILED, error.to_string()))?;
        }
        let updated = cell.set(persisted).map_err(map_env_error)?;
        if let Some(e2b) = self.e2b() {
            let _ = e2b.disconnect_if_owned_by(&target, &session_id).await;
        }
        let outcome = self.adopt_all(&cancel).await?;
        let reply = self.render(updated, Some(outcome)).await;
        self.broadcast(&session_id, &reply);
        serialize_reply(&reply)
    }
}

impl DynPlugin for SessionEnvironmentsPlugin {
    fn name(&self) -> &str {
        "SessionEnvironments"
    }

    fn injects(&self) -> Vec<TypeKey> {
        let mut injects = vec![
            self.tree.erase(),
            self.scope.erase(),
            self.lifecycle.erase(),
            self.methods.erase(),
        ];
        if let Some(store) = &self.store {
            injects.push(store.erase());
        }
        injects
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tree = ctx.require_at(&self.tree)?;
            let scope = ctx.require_at(&self.scope)?;
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let methods = ctx.require_at(&self.methods)?;
            let store = match &self.store {
                Some(key) => Some(ctx.require_at(key)?),
                None => None,
            };

            let session_id = scope.session_id().clone();
            let cleanup_root = ctx.root_ctx();
            ctx.effect(move || async move {
                if !lifecycle.unloading()
                    && let Some(e2b) = cleanup_root.get::<E2bEnvironments>()
                {
                    e2b.disconnect_owned_by(&session_id).await;
                }
                Ok(())
            })?;

            let handler = Arc::new(EnvHandler {
                tree,
                scope,
                ctx: ctx.clone(),
                key: self.environments.clone(),
                gate: tokio::sync::Mutex::new(()),
                store,
            });
            SessionMethods::register_handler(
                &methods,
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new("session.env.get", false, Interruption::Report),
                    MethodDecl::new("session.env.attach", true, Interruption::Report),
                    MethodDecl::new("session.env.set_default", true, Interruption::Report),
                    MethodDecl::new("session.env.detach", true, Interruption::Report),
                ],
                Arc::new(move |call, cancel, _| {
                    let handler = handler.clone();
                    let MethodCall { method, params, .. } = call;
                    Box::pin(async move {
                        match method.as_str() {
                            "session.env.get" => handler.get().await,
                            "session.env.attach" => handler.attach(params, cancel).await,
                            "session.env.set_default" => handler.set_default(params, cancel).await,
                            "session.env.detach" => handler.detach(params, cancel).await,
                            other => Err(RpcError::invalid(format!(
                                "unknown session.env method: {other}"
                            ))),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

async fn adopt_environments(
    scope: &SessionScope,
    line: &str,
) -> Result<dim_agent_runtime::ConfigureOutcome, RpcError> {
    let request = prompt_sources::environments_update();
    let reply = scope
        .line_call(LineCall::new(
            line,
            "prompt",
            "configure",
            vec![serde_json::to_value(&request).expect("a configure request is data")],
        ))
        .await?;
    serde_json::from_value(reply.unwrap_or_default())
        .map_err(|error| RpcError::app(-32603, "configure", error.to_string()))
}

fn map_env_error(error: SessionEnvError) -> RpcError {
    match error {
        SessionEnvError::NotAllowed { .. } => {
            RpcError::app(-32000, "env_not_allowed", error.to_string())
        }
        SessionEnvError::Offline { .. } => RpcError::app(-32000, "env_offline", error.to_string()),
        SessionEnvError::LastEnvironment => {
            RpcError::app(-32000, "env_last_remaining", error.to_string())
        }
        SessionEnvError::Invalid { .. } => RpcError::invalid(error.to_string()),
    }
}

fn serialize_reply(reply: &impl Serialize) -> Result<Value, RpcError> {
    serde_json::to_value(reply).map_err(|error| RpcError::app(-32603, FAILED, error.to_string()))
}
