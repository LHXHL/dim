use super::*;

pub(crate) struct PluginOperations {
    manager: Arc<Mutex<Option<Manager>>>,
}

impl PluginOperations {
    pub(in crate::plugin_manager) fn new(manager: Manager) -> Self {
        Self {
            manager: Arc::new(Mutex::new(Some(manager))),
        }
    }

    pub(in crate::plugin_manager) fn withdraw(&self) {
        *self.manager.lock().unwrap() = None;
    }

    pub(in crate::plugin_manager) fn manager(&self) -> Result<Manager, PluginError> {
        self.manager
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| PluginError::new("plugin_unavailable", "PluginManager is reloading"))
    }

    pub async fn call(
        &self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        self.manager()?.call(method, params, None, cancel).await
    }

    pub async fn config(
        &self,
        name: &str,
        set: Option<(String, Value)>,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        let manager = self.manager().map_err(|error| error.to_string())?;
        let (settings, sources) = manager
            .sources(name)
            .map_err(|error: PluginError| error.to_string())?;
        let Some(settings) = settings.filter(|_| !sources.is_empty()) else {
            return match set {
                None => Ok(json!({"name": name, "sources": []})),
                Some(_) => Err(format!(
                    "plugin {name:?} has no Settings source now; a plugin registers its sources while it runs"
                )),
            };
        };
        let Some((key, value)) = set else {
            let mut shown = Vec::new();
            for source in &sources {
                let name = &source.id.source;
                shown.push(
                    match settings
                        .agent_read(
                            crate::settings::ReadUser {
                                source: name.clone(),
                                scope: SettingsScope::User,
                            },
                            dim_agent_capabilities::host::cancelled_on(cancel),
                        )
                        .await
                    {
                        Ok(view) => json!({
                            "source": name,
                            "document": view.document,
                            "writeOnlySet": view.write_only,
                            "schema": source.schema,
                            "userOnly": source.user_only,
                        }),
                        Err(error) => json!({"source": name, "error": error.to_string()}),
                    },
                );
            }
            return Ok(json!({"name": name, "sources": shown}));
        };
        let (source, member) = match sources.as_slice() {
            [only] => (only, key.as_str()),
            _ => key
                .split_once('.')
                .and_then(|(source, member)| {
                    sources
                        .iter()
                        .find(|declared| declared.id.source == source)
                        .map(|declared| (declared, member))
                })
                .ok_or_else(|| {
                    let names: Vec<_> = sources.iter().map(|s| s.id.source.as_str()).collect();
                    format!(
                        "plugin {name:?} has several sources ({}); write the key as <source>.<key>",
                        names.join(", ")
                    )
                })?,
        };
        let source_name = source.id.source.clone();
        let pointer = format!("/{}", member.replace('~', "~0").replace('/', "~1"));
        let view = settings
            .agent_set(
                crate::settings::AgentSet {
                    source: source_name.clone(),
                    scope: SettingsScope::User,
                    pointer,
                    value,
                },
                dim_agent_capabilities::host::cancelled_on(cancel),
            )
            .await
            .map_err(|error| error.to_string())?;
        Ok(json!({
            "source": source_name,
            "document": view.document,
            "writeOnlySet": view.write_only,
        }))
    }
}

#[derive(Clone)]
pub(crate) struct Owners {
    pub(super) ctx: Ctx,
    pub(super) skills: Key<SkillsCatalog>,
    pub(super) mcp: Key<McpService>,
    pub(super) hooks: Key<HooksService>,
    pub(super) ui: Key<UiExtensions>,
    pub(super) refusals: Arc<Mutex<BTreeMap<(String, Kind), OwnRefusal>>>,
}

pub(in crate::plugin_manager) const OWNERS: [(&str, Kind); 4] = [
    ("SkillsCatalog", Kind::Skills),
    ("Mcp", Kind::Mcp),
    ("HooksSettings", Kind::Hooks),
    ("UiExtensions", Kind::Ui),
];

pub(in crate::plugin_manager) type Refusal = (Kind, String, Option<&'static str>);

pub(in crate::plugin_manager) type OwnRefusal = (String, &'static str);

pub(in crate::plugin_manager) struct ContentError {
    detail: String,
    reason: &'static str,
}

pub(in crate::plugin_manager) fn refused_entries(refusals: &[Refusal]) -> Vec<Value> {
    refusals
        .iter()
        .map(|(kind, error, reason)| match reason {
            Some(reason) => json!({"kind": kind, "error": error, "reason": reason}),
            None => json!({"kind": kind, "error": error}),
        })
        .collect()
}

pub(in crate::plugin_manager) fn refused(kind: Kind, error: impl std::fmt::Display) -> Refusal {
    (kind, error.to_string(), None)
}

pub(in crate::plugin_manager) fn refused_content(kind: Kind, error: &ContentError) -> Refusal {
    (kind, error.detail.clone(), Some(error.reason))
}

pub(in crate::plugin_manager) fn utf8_path(path: &Path) -> Result<String, ContentError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| ContentError {
            detail: format!("{}: path is not valid UTF-8", path.display()),
            reason: "the path is not valid UTF-8",
        })
}

pub(in crate::plugin_manager) fn read_content(path: &Path) -> Result<Value, ContentError> {
    let bytes = std::fs::read(path).map_err(|error| ContentError {
        detail: format!("{}: {error}", path.display()),
        reason: "the file could not be read",
    })?;
    serde_json::from_slice(&bytes).map_err(|error| ContentError {
        detail: format!("{}: {error}", path.display()),
        reason: "the file is not valid JSON",
    })
}

pub(in crate::plugin_manager) fn skill_issues(issues: Vec<SkillIssue>) -> Option<String> {
    let issues: Vec<String> = issues
        .into_iter()
        .map(|issue| match issue {
            SkillIssue::InvalidManifest { path, reason }
            | SkillIssue::Unreadable { path, reason } => format!("{}: {reason}", path.display()),
            SkillIssue::RootUnreadable { root, reason } => {
                format!("{}: {reason}", root.display())
            }
            SkillIssue::ScanLimitReached { root } => {
                format!("{}: Skill scan limit reached", root.display())
            }
        })
        .collect();
    (!issues.is_empty()).then(|| issues.join("; "))
}

impl Owners {
    pub fn new(
        ctx: Ctx,
        names: &Names<'_>,
        refusals: Arc<Mutex<BTreeMap<(String, Kind), OwnRefusal>>>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            ctx,
            skills: names.key()?,
            mcp: names.key()?,
            hooks: names.key()?,
            ui: names.key()?,
            refusals,
        })
    }

    pub(in crate::plugin_manager) async fn held(&self, kinds: &[Kind]) -> BTreeSet<String> {
        let mut held = BTreeSet::new();
        if kinds.contains(&Kind::Skills)
            && let Some(catalog) = self.ctx.get_at(&self.skills)
        {
            match catalog.plugins().await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "Skills plugin roots unreadable"),
            }
        }
        if kinds.contains(&Kind::Mcp)
            && let Some(mcp) = self.ctx.get_at(&self.mcp)
        {
            match mcp.plugins().await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "MCP plugin documents unreadable"),
            }
        }
        if kinds.contains(&Kind::Hooks)
            && let Some(hooks) = self.ctx.get_at(&self.hooks)
        {
            match hooks.plugins().await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "Hooks plugin documents unreadable"),
            }
        }
        if kinds.contains(&Kind::Ui)
            && let Some(ui) = self.ctx.get_at(&self.ui)
        {
            held.extend(ui.plugins());
        }
        held
    }

    pub(in crate::plugin_manager) async fn register(
        &self,
        plugin: &str,
        dir: &Path,
        manifest: &Manifest,
        kinds: &[Kind],
        outcome: &mut Outcome,
    ) {
        if kinds.contains(&Kind::Ui) {
            match self.ctx.get_at(&self.ui) {
                Some(ui) => {
                    if let Err(error) = ui
                        .register(crate::ui::extensions::RegisterRequest {
                            plugin: plugin.to_owned(),
                            name: manifest.name.clone(),
                            package: manifest.ui.clone(),
                        })
                        .await
                    {
                        outcome.refused.push(refused(Kind::Ui, error));
                    }
                }
                None if manifest.ui.is_some() => outcome.skipped.push(Kind::Ui),
                None => {}
            }
        }
        if kinds.contains(&Kind::Skills) {
            self.clear_refusal(plugin, Kind::Skills);
            match (self.ctx.get_at(&self.skills), &manifest.skills) {
                (None, Some(_)) => outcome.skipped.push(Kind::Skills),
                (None, None) => {}
                (Some(catalog), Some(root)) => match utf8_path(root) {
                    Ok(root) => {
                        let request = SkillRoot {
                            plugin: plugin.into(),
                            root,
                        };
                        match catalog.register(request).await {
                            Ok(issues) => {
                                if let Some(error) = skill_issues(issues) {
                                    outcome.refused.push(refused(Kind::Skills, error));
                                }
                            }
                            Err(error) => outcome.refused.push(refused(Kind::Skills, error)),
                        }
                    }
                    Err(error) => {
                        let _ = catalog
                            .withdraw(PluginRoot {
                                plugin: plugin.into(),
                            })
                            .await;
                        self.keep_refusal(plugin, Kind::Skills, &error);
                        outcome.refused.push(refused_content(Kind::Skills, &error));
                    }
                },
                (Some(catalog), None) => {
                    let request = PluginRoot {
                        plugin: plugin.into(),
                    };
                    if let Err(error) = catalog.withdraw(request).await {
                        tracing::warn!(%plugin, %error, "Skills withdrawal refused");
                        let failure = ContentError {
                            detail: error.to_string(),
                            reason: "previous skills could not be withdrawn",
                        };
                        self.keep_refusal(plugin, Kind::Skills, &failure);
                        outcome
                            .refused
                            .push(refused_content(Kind::Skills, &failure));
                    }
                }
            }
        }
        if kinds.contains(&Kind::Mcp) {
            self.clear_refusal(plugin, Kind::Mcp);
            match (self.ctx.get_at(&self.mcp), &manifest.mcp) {
                (None, Some(_)) => outcome.skipped.push(Kind::Mcp),
                (None, None) => {}
                (Some(mcp), Some(path)) => {
                    match utf8_path(dir).and_then(|dir| Ok((dir, read_content(path)?))) {
                        Ok((dir, document)) => {
                            if let Err(error) = mcp
                                .register(crate::mcp::RegisterMcpPlugin {
                                    plugin: plugin.into(),
                                    dir,
                                    document,
                                })
                                .await
                            {
                                outcome.refused.push((
                                    Kind::Mcp,
                                    error.to_string(),
                                    error.reason(),
                                ));
                            }
                        }
                        Err(error) => {
                            let _ = mcp
                                .withdraw(crate::mcp::McpPluginRequest {
                                    plugin: plugin.into(),
                                })
                                .await;
                            self.keep_refusal(plugin, Kind::Mcp, &error);
                            outcome.refused.push(refused_content(Kind::Mcp, &error));
                        }
                    }
                }
                (Some(mcp), None) => {
                    if let Err(error) = mcp
                        .withdraw(crate::mcp::McpPluginRequest {
                            plugin: plugin.into(),
                        })
                        .await
                    {
                        tracing::warn!(%plugin, %error, "MCP withdrawal refused");
                        let failure = ContentError {
                            detail: error.to_string(),
                            reason: "previous MCP servers could not be withdrawn",
                        };
                        self.keep_refusal(plugin, Kind::Mcp, &failure);
                        outcome.refused.push(refused_content(Kind::Mcp, &failure));
                    }
                }
            }
        }
        if kinds.contains(&Kind::Hooks) {
            self.clear_refusal(plugin, Kind::Hooks);
            match (self.ctx.get_at(&self.hooks), &manifest.hooks) {
                (None, Some(_)) => outcome.skipped.push(Kind::Hooks),
                (None, None) => {}
                (Some(hooks), Some(path)) => {
                    match utf8_path(dir).and_then(|dir| Ok((dir, read_content(path)?))) {
                        Ok((dir, document)) => {
                            if let Err(error) = hooks
                                .register(
                                    crate::plugin_manager::hooks_settings::RegisterHooksPlugin {
                                        plugin: plugin.into(),
                                        dir,
                                        document,
                                    },
                                )
                                .await
                            {
                                outcome.refused.push((
                                    Kind::Hooks,
                                    error.to_string(),
                                    error.reason(),
                                ));
                            }
                        }
                        Err(error) => {
                            let _ = hooks
                                .withdraw(
                                    crate::plugin_manager::hooks_settings::HooksPluginRequest {
                                        plugin: plugin.into(),
                                    },
                                )
                                .await;
                            self.keep_refusal(plugin, Kind::Hooks, &error);
                            outcome.refused.push(refused_content(Kind::Hooks, &error));
                        }
                    }
                }
                (Some(hooks), None) => {
                    if let Err(error) = hooks
                        .withdraw(crate::plugin_manager::hooks_settings::HooksPluginRequest {
                            plugin: plugin.into(),
                        })
                        .await
                    {
                        tracing::warn!(%plugin, %error, "Hooks withdrawal refused");
                        let failure = ContentError {
                            detail: error.to_string(),
                            reason: "previous hooks could not be withdrawn",
                        };
                        self.keep_refusal(plugin, Kind::Hooks, &failure);
                        outcome.refused.push(refused_content(Kind::Hooks, &failure));
                    }
                }
            }
        }
    }

    pub(in crate::plugin_manager) async fn withdraw(
        &self,
        plugin: &str,
        kinds: &[Kind],
    ) -> Result<(), Vec<(Kind, String)>> {
        let mut errors = Vec::new();
        if kinds.contains(&Kind::Ui) {
            if let Some(ui) = self.ctx.get_at(&self.ui) {
                ui.withdraw(crate::ui::extensions::PluginRequest {
                    plugin: plugin.to_owned(),
                })
                .await;
            }
            self.clear_refusal(plugin, Kind::Ui);
        }
        if kinds.contains(&Kind::Skills) {
            match self.ctx.get_at(&self.skills) {
                Some(catalog) => match catalog
                    .withdraw(PluginRoot {
                        plugin: plugin.into(),
                    })
                    .await
                {
                    Ok(()) => self.clear_refusal(plugin, Kind::Skills),
                    Err(error) => {
                        tracing::warn!(%plugin, %error, "Skills withdrawal refused");
                        let detail = error.to_string();
                        self.keep_refusal(
                            plugin,
                            Kind::Skills,
                            &ContentError {
                                detail: detail.clone(),
                                reason: "previous skills could not be withdrawn",
                            },
                        );
                        errors.push((Kind::Skills, detail));
                    }
                },
                None => self.clear_refusal(plugin, Kind::Skills),
            }
        }
        if kinds.contains(&Kind::Mcp) {
            match self.ctx.get_at(&self.mcp) {
                Some(mcp) => match mcp
                    .withdraw(crate::mcp::McpPluginRequest {
                        plugin: plugin.into(),
                    })
                    .await
                {
                    Ok(()) => self.clear_refusal(plugin, Kind::Mcp),
                    Err(error) => {
                        tracing::warn!(%plugin, %error, "MCP withdrawal refused");
                        let detail = error.to_string();
                        self.keep_refusal(
                            plugin,
                            Kind::Mcp,
                            &ContentError {
                                detail: detail.clone(),
                                reason: "previous MCP servers could not be withdrawn",
                            },
                        );
                        errors.push((Kind::Mcp, detail));
                    }
                },
                None => self.clear_refusal(plugin, Kind::Mcp),
            }
        }
        if kinds.contains(&Kind::Hooks) {
            match self.ctx.get_at(&self.hooks) {
                Some(hooks) => match hooks
                    .withdraw(crate::plugin_manager::hooks_settings::HooksPluginRequest {
                        plugin: plugin.into(),
                    })
                    .await
                {
                    Ok(()) => self.clear_refusal(plugin, Kind::Hooks),
                    Err(error) => {
                        tracing::warn!(%plugin, %error, "Hooks withdrawal refused");
                        let detail = error.to_string();
                        self.keep_refusal(
                            plugin,
                            Kind::Hooks,
                            &ContentError {
                                detail: detail.clone(),
                                reason: "previous hooks could not be withdrawn",
                            },
                        );
                        errors.push((Kind::Hooks, detail));
                    }
                },
                None => self.clear_refusal(plugin, Kind::Hooks),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    pub(in crate::plugin_manager) fn keep_refusal(
        &self,
        plugin: &str,
        kind: Kind,
        error: &ContentError,
    ) {
        self.refusals.lock().unwrap().insert(
            (plugin.to_owned(), kind),
            (error.detail.clone(), error.reason),
        );
    }

    pub(in crate::plugin_manager) fn clear_refusal(&self, plugin: &str, kind: Kind) {
        self.refusals
            .lock()
            .unwrap()
            .remove(&(plugin.to_owned(), kind));
    }

    pub(in crate::plugin_manager) async fn refused(
        &self,
        plugin: &str,
        manifest: &Manifest,
    ) -> Vec<Refusal> {
        let mut found = Vec::new();
        if let Some(ui) = self.ctx.get_at(&self.ui)
            && let Some(error) = ui.refusal(crate::ui::extensions::PluginRequest {
                plugin: plugin.to_owned(),
            })
        {
            found.push(refused(Kind::Ui, error));
        }
        if let Some(catalog) = self.ctx.get_at(&self.skills) {
            let own_skills = self
                .refusals
                .lock()
                .unwrap()
                .get(&(plugin.to_owned(), Kind::Skills))
                .cloned();
            if let Some((detail, reason)) = own_skills {
                found.push((Kind::Skills, detail, Some(reason)));
            } else if manifest.skills.is_some() {
                match catalog
                    .issues(PluginRoot {
                        plugin: plugin.into(),
                    })
                    .await
                {
                    Ok(issues) => {
                        found.extend(skill_issues(issues).map(|e| refused(Kind::Skills, e)));
                    }
                    Err(error) => found.push(refused(Kind::Skills, error)),
                }
            }
        }
        if let Some(mcp) = self.ctx.get_at(&self.mcp) {
            let own_mcp = self
                .refusals
                .lock()
                .unwrap()
                .get(&(plugin.to_owned(), Kind::Mcp))
                .cloned();
            if let Some((detail, reason)) = own_mcp {
                found.push((Kind::Mcp, detail, Some(reason)));
            } else if manifest.mcp.is_some()
                && let Some((error, reason)) = mcp.refusal(crate::mcp::McpPluginRequest {
                    plugin: plugin.into(),
                })
            {
                found.push((Kind::Mcp, error, reason));
            }
        }
        if let Some(hooks) = self.ctx.get_at(&self.hooks) {
            let own_hooks = self
                .refusals
                .lock()
                .unwrap()
                .get(&(plugin.to_owned(), Kind::Hooks))
                .cloned();
            if let Some((detail, reason)) = own_hooks {
                found.push((Kind::Hooks, detail, Some(reason)));
            } else if manifest.hooks.is_some()
                && let Some(refusal) =
                    hooks.refusal(crate::plugin_manager::hooks_settings::HooksPluginRequest {
                        plugin: plugin.into(),
                    })
            {
                found.push((Kind::Hooks, refusal.detail, refusal.reason));
            }
        }
        found
    }
}
