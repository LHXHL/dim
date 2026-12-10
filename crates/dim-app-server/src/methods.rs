use dim_agent_capabilities::methods::{
    Accepted, CallSite, Check, ForeignCallError, ForeignMethodCall, ForeignMethodReply, Handler,
    MethodDecl, MethodListed, MethodRegistrationError, MethodTable, ReservedMethods, RpcError,
    SessionMethods, valid_name, within,
};
use dim_agent_runtime::Session;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, FiberState, Key, Snapshot};
use rutis_loader::Loader;
use rutis_loader::report::EntryStatus;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectionScope {
    #[serde(default, deserialize_with = "crate::protocol::optional_non_null")]
    pub cwd: Option<String>,
}

pub struct ManagementMethods {
    table: Arc<MethodTable>,
    loader: Option<Loader>,
    closing: CancellationToken,
}

impl ManagementMethods {
    pub(crate) fn check_namespace(
        namespace: &str,
    ) -> std::result::Result<(), MethodRegistrationError> {
        if !valid_name(namespace) {
            return Err(MethodRegistrationError::Invalid {
                message: "Invalid management namespace".into(),
            });
        }
        if ["hello", "daemon", "agent", "approval", "session"]
            .iter()
            .any(|reserved| within(namespace, reserved))
            || namespace
                .split('.')
                .scan(String::new(), |prefix, part| {
                    if !prefix.is_empty() {
                        prefix.push('.');
                    }
                    prefix.push_str(part);
                    Some(crate::protocol::is_builtin_method(prefix))
                })
                .any(|reserved| reserved)
        {
            return Err(MethodRegistrationError::Reserved {
                message: "Invalid management namespace".into(),
            });
        }
        Ok(())
    }

    fn check() -> Check {
        Arc::new(|namespace, declarations| {
            Self::check_namespace(namespace)?;
            if declarations.iter().any(|decl| {
                crate::protocol::is_builtin_method(&decl.name)
                    || decl
                        .notifications
                        .iter()
                        .any(|name| crate::protocol::is_builtin_notification(name))
            }) {
                return Err(MethodRegistrationError::Reserved {
                    message: "Invalid management contribution".into(),
                });
            }
            Ok(())
        })
    }

    pub fn register_handler(
        methods: &Self,
        ctx: &Ctx,
        namespace: &str,
        declarations: Vec<MethodDecl>,
        handler: Handler,
    ) -> Result<(), rutis::Error> {
        if methods.closing.is_cancelled() {
            return Err(MethodRegistrationError::Closed {
                message: "Management methods are closed".into(),
            }
            .into());
        }
        methods
            .table
            .register(ctx, namespace, declarations, handler)
            .map_err(rutis::Error::from)
    }

    pub fn call(
        methods: &Self,
        method: String,
        params: Value,
        site: Option<CallSite>,
        entry_stopping: CancellationToken,
        progress: impl Fn(Value) + Send + Sync + 'static,
    ) -> Result<Accepted, RpcError> {
        if methods.closing.is_cancelled() {
            return Err(RpcError::reloading());
        }
        let loader = &methods.loader;
        methods
            .table
            .call_with_withdrawn(
                method,
                params,
                site,
                entry_stopping,
                progress,
                |row| match (row, loader) {
                    (Some(row), Some(loader)) => match loader.get(row) {
                        Some(row) => {
                            not_active(row.status)?;
                            Ok(RpcError::unknown_method())
                        }
                        None => Err(RpcError::unknown_method()),
                    },
                    (None, _) => Err(RpcError::unknown_method()),
                    (Some(_), None) => Err(RpcError::reloading()),
                },
            )
    }
}

#[rutis::service]
impl ManagementMethods {
    pub fn register(
        &self,
        ctx: &Ctx,
        namespace: String,
        declarations: Vec<MethodDecl>,
        call: impl Fn(
            ForeignMethodCall,
        )
            -> BoxFuture<'static, std::result::Result<ForeignMethodReply, ForeignCallError>>
        + Send
        + Sync
        + 'static,
    ) -> std::result::Result<(), MethodRegistrationError> {
        if self.closing.is_cancelled() {
            return Err(MethodRegistrationError::Closed {
                message: "Management methods are closed".into(),
            });
        }
        self.table
            .register_foreign(ctx, &namespace, declarations, Arc::new(call))
    }

    pub async fn cancelled(&self, call_id: String) -> bool {
        self.table.cancelled(&call_id).await
    }

    pub fn progress(&self, call_id: String, data: Value) {
        self.table.progress(&call_id, data);
    }

    pub fn holds(&self, name: &str) -> bool {
        self.table.holds(name)
    }

    pub fn listed(&self) -> Vec<MethodListed> {
        self.table.listed_summary()
    }
}

pub struct ManagementMethodsPlugin {
    table: Key<ManagementMethods>,
}
impl ManagementMethodsPlugin {
    pub fn new(names: &dim_agent_runtime::Names<'_>) -> Result<Self, rutis::Error> {
        Ok(Self {
            table: names.key()?,
        })
    }
    pub fn typed(catalog: &dim_agent_runtime::names::ServiceCatalog) -> Result<Self, rutis::Error> {
        let build = Default::default();
        let plugin = Self::new(&dim_agent_runtime::Names::copy(catalog, &build))?;
        Ok(plugin)
    }
}
impl rutis::Plugin for ManagementMethodsPlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "ManagementMethods"
    }
    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        let table = Arc::new(MethodTable::new(ManagementMethods::check()));
        let methods = Arc::new(ManagementMethods {
            table,
            loader: ctx.get::<Loader>().map(|loader| (*loader).clone()),
            closing: ctx.cancellation_token(),
        });
        ctx.provide_at(self.table.clone(), methods)?;
        Ok(())
    }
}

pub(crate) fn reserved_for_sessions() -> ReservedMethods {
    ReservedMethods::new(Arc::new(|namespace, declarations| {
        let overlaps = |other: &str| within(namespace, other) || within(other, namespace);
        if !valid_name(namespace) {
            return Err(MethodRegistrationError::Invalid {
                message: format!("invalid Session namespace {namespace}"),
            });
        }
        if ["hello", "daemon", "agent", "approval"]
            .iter()
            .any(|root| within(namespace, root))
            || crate::protocol::builtin_methods().any(overlaps)
            || declarations.iter().any(|decl| {
                decl.notifications
                    .iter()
                    .any(|name| crate::protocol::is_builtin_notification(name))
            })
        {
            return Err(MethodRegistrationError::Reserved {
                message: format!("invalid Session namespace {namespace}"),
            });
        }
        Ok(())
    }))
}

fn unavailable() -> RpcError {
    RpcError::app(
        -32000,
        "service_unavailable",
        "Service is unavailable until it is fixed or restarted",
    )
}

fn not_active(status: EntryStatus) -> Result<(), RpcError> {
    match status {
        EntryStatus::Disabled => Err(RpcError::unknown_method()),
        EntryStatus::Inactive => Err(RpcError::reloading()),
        EntryStatus::Running(Snapshot { state, .. }) => match state {
            FiberState::Pending | FiberState::Loading | FiberState::Unloading => {
                Err(RpcError::reloading())
            }
            FiberState::Active => Ok(()),
            FiberState::Failed | FiberState::Disposed => Err(unavailable()),
        },
        EntryStatus::Unresolved(_) | EntryStatus::Stopped => Err(unavailable()),
        _ => Err(unavailable()),
    }
}

pub(crate) fn session_call(
    loader: &Loader,
    session: &Session,
    method: String,
    params: Value,
    site: Option<CallSite>,
    entry_stopping: CancellationToken,
    progress: impl Fn(Value) + Send + Sync + 'static,
) -> Result<Accepted, RpcError> {
    let table = session.session_service::<SessionMethods>()?;
    SessionMethods::call_with_withdrawn(
        &table,
        method,
        params,
        site,
        entry_stopping,
        progress,
        |row| {
            let instance = session.instance()?;
            let copy = row.and_then(|row| {
                loader.entries().into_iter().find(|entry| {
                    entry.id == row
                        && entry
                            .instance
                            .as_ref()
                            .and_then(|copy| copy.chain.first())
                            .is_some_and(|(_, id)| *id == instance)
                })
            });
            if let Some(copy) = copy {
                not_active(copy.status)?;
            }
            Ok(RpcError::reloading())
        },
    )
}

pub(crate) fn session_listed(
    management: &ManagementMethods,
    session: &Session,
) -> Result<Vec<MethodListed>, RpcError> {
    let table = session
        .session_service::<SessionMethods>()
        .map_err(RpcError::from_session_read)?;
    Ok(table
        .listed()
        .into_iter()
        .filter(|decl| !management.holds(&decl.name))
        .collect())
}

#[cfg(test)]
mod tests;
