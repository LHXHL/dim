//! The management method table and Rpc's lookups through the method tables
//! (methods contract A.1, §3.2). A part registers a namespace with the table
//! of its scope until it unloads; Rpc reads the table on each call and
//! depends on no provider, so a provider that is reloading, Pending or Failed
//! affects only its own namespace. Accepted calls belong to their provider.
use dim_agent_capabilities::methods::{
    Accepted, CallSite, Check, MethodDecl, MethodTable, ReservedMethods, RpcError, SessionMethods,
    valid_name, within,
};
use dim_agent_runtime::Session;
use rutis::Ctx;
use rutis::host::{CtxHost, ErrorKind, Key};
use rutis::host::{FiberState, Snapshot};
use rutis_bridge::session::{Error as BridgeError, HostDispatch, Reply, Value as BridgeValue};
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

/// The process's management methods: the namespaces process plugins
/// register, which Rpc serves to protected local connections.
pub struct ManagementMethods {
    table: Arc<MethodTable>,
    loader: Loader,
}

impl ManagementMethods {
    /// Management methods are about the host, never a Session. The `session`
    /// root belongs to built-ins and Session-scoped methods, so contributed
    /// methods cannot impersonate Session traffic.
    pub(crate) fn check_namespace(namespace: &str) -> Result<(), rutis::Error> {
        if !valid_name(namespace)
            || ["hello", "daemon", "agent", "approval", "session"]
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
            return Err(rutis::Error::from(ErrorKind::PluginFailed(
                "Invalid management namespace".into(),
            )));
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
                return Err(rutis::Error::from(ErrorKind::PluginFailed(
                    "Invalid management contribution".into(),
                )));
            }
            Ok(())
        })
    }

    /// Registers `namespace` on behalf of the part that owns `ctx`, until
    /// that part unloads.
    pub fn register(
        &self,
        ctx: &Ctx,
        namespace: &str,
        declarations: Vec<MethodDecl>,
        handler: dim_agent_capabilities::methods::Handler,
    ) -> Result<(), rutis::Error> {
        self.table.register(ctx, namespace, declarations, handler)
    }

    /// Dispatches one client call to the namespace that registered it. The
    /// lookup, the admission and the answer for a namespace that was
    /// withdrawn are this table's: a name no namespace holds is
    /// `unknown_method`, a withdrawn one answers from the status of the row
    /// that registered it.
    pub fn call(
        &self,
        method: String,
        params: Value,
        site: Option<CallSite>,
        entry_stopping: CancellationToken,
        progress: impl Fn(Value) + Send + Sync + 'static,
    ) -> Result<Accepted, RpcError> {
        let loader = &self.loader;
        self.table
            .call_with_withdrawn(
                method,
                params,
                site,
                entry_stopping,
                progress,
                |row| match row.and_then(|row| loader.get(row)) {
                    Some(row) => not_active(row.status),
                    None => Err(RpcError::unknown_method()),
                },
            )
    }

    /// Whether a registered or withdrawn management namespace holds `name`.
    pub(crate) fn holds(&self, name: &str) -> bool {
        self.table.holds(name)
    }

    /// The methods every registered management namespace declares.
    pub(crate) fn listed(&self) -> Vec<MethodDecl> {
        self.table.listed()
    }
}

impl HostDispatch for ManagementMethods {
    fn methods(&self) -> Option<Value> {
        Some(serde_json::json!({ "register": "async" }))
    }
    fn invoke(&self, method: &str, args: BridgeValue) -> Reply {
        if method != "register" {
            return Err(BridgeError::value(format!("no method {method}")));
        }
        dim_agent_capabilities::methods::register_foreign(&self.table, args)
    }
}

/// Process part: the management method table, at its native key and, for
/// other languages, at its dispatcher key.
pub struct ManagementMethodsPlugin {
    table: Key<ManagementMethods>,
    loader: Key<Loader>,
}
impl ManagementMethodsPlugin {
    pub fn new(names: &dim_agent_runtime::Names<'_>) -> Result<Self, rutis::Error> {
        Ok(Self {
            table: names.key()?,
            loader: names.key()?,
        })
    }
    /// This part keyed from `catalog`, to mount it directly.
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
            table: table.clone(),
            loader: (*ctx.require_at(&self.loader)?).clone(),
        });
        ctx.provide_at(
            rutis_bridge::session::host_key(
                &dim_agent_runtime::names::name_of::<ManagementMethods>(),
            ),
            methods.clone(),
        )?;
        ctx.provide_at(self.table.clone(), methods)?;
        Ok(())
    }
}

/// The names a Session namespace may not take: the protocol's roots and
/// built-ins (methods contract A.1). A Session namespace may lie under
/// `session`, but never equals, contains or lies inside an exact built-in.
pub(crate) fn reserved_for_sessions() -> ReservedMethods {
    ReservedMethods::new(Arc::new(|namespace, declarations| {
        let overlaps = |other: &str| within(namespace, other) || within(other, namespace);
        if !valid_name(namespace)
            || ["hello", "daemon", "agent", "approval"]
                .iter()
                .any(|root| within(namespace, root))
            || crate::protocol::builtin_methods().any(overlaps)
            || declarations.iter().any(|decl| {
                decl.notifications
                    .iter()
                    .any(|name| crate::protocol::is_builtin_notification(name))
            })
        {
            return Err(rutis::Error::from(ErrorKind::PluginFailed(
                format!("invalid Session namespace {namespace}").into(),
            )));
        }
        Ok(())
    }))
}

/// Unlike `service_reloading`, a retry fails the same way until the owner is
/// fixed or restarted.
fn unavailable() -> RpcError {
    RpcError::app(
        -32000,
        "service_unavailable",
        "Service is unavailable until it is fixed or restarted",
    )
}

/// What a call answers when its namespace has no active provider, from the
/// status of the loader row that provides it (methods contract §3.2): `Ok`
/// when the row is Active, so the caller reads the provider again. Each
/// known state is named, and a new `FiberState` does not compile until it is
/// placed.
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

/// Admits a Session method call through the Session's own table. A namespace
/// withdrawn in this Session answers from the row that registered it: its
/// copy in this Session, if it is a row of the `session` group, or a part
/// between generations, which is `service_reloading`.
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
    let instance = session.instance()?;
    table
        .0
        .call_with_withdrawn(method, params, site, entry_stopping, progress, |row| {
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
            match copy {
                Some(copy) => not_active(copy.status),
                None => Err(RpcError::reloading()),
            }
        })
}

/// The methods `session.methods` lists: those of the namespaces registered
/// in this Session now, except names a management namespace holds, which
/// routing sends to management even when their params name a Session.
pub(crate) fn session_listed(
    management: &ManagementMethods,
    session: &Session,
) -> Result<Vec<MethodDecl>, RpcError> {
    Ok(session
        .session_service::<SessionMethods>()?
        .listed()
        .into_iter()
        .filter(|decl| !management.holds(&decl.name))
        .collect())
}

#[cfg(test)]
mod tests;
