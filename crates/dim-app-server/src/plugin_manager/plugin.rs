use super::*;

pub(crate) struct PluginManagerPlugin {
    state: Arc<State>,
    plugin_tools: bool,
    loader: Key<Loader>,
    methods: Key<ManagementMethods>,
    parts: Key<PartRegistry>,
    skills: Key<SkillsCatalog>,
    mcp: Key<McpService>,
    hooks: Key<HooksService>,
    ui: Key<UiExtensions>,
    runtimes: Key<crate::plugin_manager::runtime_manager::RuntimeService>,
    settings: Key<Settings>,
}

impl PluginManagerPlugin {
    pub fn new(names: &Names<'_>, state: Arc<State>, plugin_tools: bool) -> rutis::Result<Self> {
        Ok(Self {
            state,
            plugin_tools,
            loader: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
            skills: names.key()?,
            mcp: names.key()?,
            hooks: names.key()?,
            ui: names.key()?,
            runtimes: names.key()?,
            settings: names.key()?,
        })
    }
}

impl DynPlugin for PluginManagerPlugin {
    fn name(&self) -> &str {
        "PluginManager"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.loader.erase(),
            self.methods.erase(),
            self.parts.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let manager = Manager {
                state: self.state.clone(),
                loader: ctx.require_at(&self.loader)?,
                owners: Owners {
                    ctx: ctx.clone(),
                    skills: self.skills.clone(),
                    mcp: self.mcp.clone(),
                    hooks: self.hooks.clone(),
                    ui: self.ui.clone(),
                    refusals: self.state.refusals.clone(),
                },
                ctx: ctx.clone(),
                runtimes: self.runtimes.clone(),
                settings: self.settings.clone(),
            };
            let methods = ctx.require_at(&self.methods)?;
            let handler = manager.clone();
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "plugin",
                METHODS
                    .iter()
                    .map(|name| MethodDecl {
                        progress: matches!(*name, "plugin.install" | "plugin.update"),
                        ..MethodDecl::new(name, *name != "plugin.list", Interruption::Report)
                    })
                    .collect(),
                Arc::new(move |call, stopping, progress| {
                    let MethodCall { method, params, .. } = call;
                    let manager = handler.clone();
                    Box::pin(async move {
                        manager
                            .call(&method, params, Some(&progress), &stopping)
                            .await
                            .map(|value| management::reply(&method, value))
                            .map_err(management::error)
                    })
                }),
            )?;
            let background = manager.clone();
            if self.plugin_tools {
                let parts = ctx.require_at(&self.parts)?;
                let operations = Arc::new(PluginOperations::new(manager.clone()));
                let withdrawn = operations.clone();
                ctx.effect(move || async move {
                    withdrawn.withdraw();
                    Ok(())
                })?;
                ctx.provide_as::<PluginOperations>(operations)?;
                parts.register(ctx, PartScope::Session, "PluginTools", move |mount| {
                    Ok(Some(Box::new(tools::PluginTools::new(mount.names)?)))
                })?;
            }
            if !self.state.reacquire_started.swap(true, Ordering::AcqRel) {
                let cancel = ctx.cancellation_token();
                tokio::spawn(async move {
                    background.reacquire_optional(&cancel).await;
                });
            }
            Ok(Effect::Done)
        })
    }
}
