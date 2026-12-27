mod conversation;
mod draft;
mod evidence;
pub mod redaction;
mod render;

use dim_agent_capabilities::methods::ManagementMethods;
use dim_agent_capabilities::{methods::SessionMethods, timeline_tree::TimelineTree};
use dim_agent_runtime::{
    AgentBuilder, Names, PartRegistry, PartScope, SessionLifecycle, SessionScope,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};

pub fn install(builder: &mut AgentBuilder) {
    builder.plugin(|names| {
        Ok(Box::new(Report {
            methods: names.key()?,
            parts: names.key()?,
        }))
    });
}

struct Report {
    methods: Key<ManagementMethods>,
    parts: Key<PartRegistry>,
}

impl DynPlugin for Report {
    fn name(&self) -> &str {
        "Report"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.methods.erase(), self.parts.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let parts = ctx.require_at(&self.parts)?;
            let (decls, handler) = draft::prepare(ctx, "report", None)?;
            ManagementMethods::register_handler(&methods, ctx, "report", decls, handler)?;
            parts.register(ctx, PartScope::Session, "ReportSession", |mount| {
                Ok(Some(Box::new(ReportSession::new(mount.names)?)))
            })?;
            Ok(Effect::Done)
        })
    }
}

struct ReportSession {
    platform: Key<dim_agent_capabilities::host_platform::HostPlatform>,
    methods: Key<SessionMethods>,
    lifecycle: Key<SessionLifecycle>,
    scope: Key<SessionScope>,
    tree: Key<TimelineTree>,
}

impl ReportSession {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            methods: names.key()?,
            lifecycle: names.key()?,
            scope: names.key()?,
            platform: names.key()?,
            tree: names.key()?,
        })
    }
}

impl DynPlugin for ReportSession {
    fn name(&self) -> &str {
        "ReportSession"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.methods.erase(),
            self.lifecycle.erase(),
            self.scope.erase(),
            self.tree.erase(),
            self.platform.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let platform = ctx
                .require_at(&self.platform)?
                .info()
                .await
                .map_err(|error| rutis::Error::msg(error.to_string()))?;
            let scope = ctx.require_at(&self.scope)?;
            let session = draft::Session {
                lifecycle: ctx.require_at(&self.lifecycle)?,
                id: scope.session_id(),
                scope,
                home: platform.home,
                tree: ctx.require_at(&self.tree)?,
            };
            let (decls, handler) = draft::prepare(ctx, "session.report", Some(session))?;
            SessionMethods::register_handler(&methods, ctx, "session.report", decls, handler)?;
            Ok(Effect::Done)
        })
    }
}
