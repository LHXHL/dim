use dim_agent_capabilities::{
    adapters::DefaultPrepareModelPlugin,
    context_model::ProductContextModel,
    defaults,
    history::HistoryRenderer,
    host::{IdentityContext, PrepareContextHost},
    model_provider::ModelProviderPlugin,
    prompt_sources::PromptSourcesConfig,
    summary_strategy::ProductSummaryStrategyConfig,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::{AgentBuilder, AgentConfig, Feature};
use dim_agent_types::ModelSelection;
use dim_app_server::{
    RunningServer, ServerConfig, serve, session_typescript::SessionTypeScriptConfig,
};
use rutis::host::diagnostics::RuntimeDiagnostics;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Debug, Default)]
pub struct Overrides {
    pub base_prompt: Option<Arc<str>>,
    pub summary_prompt: Option<Arc<str>>,
    pub plugin_configs: BTreeMap<String, Value>,
    pub branch_description: Option<Arc<str>>,
    pub roster_closing: Option<Arc<str>>,
    pub default_note: Option<Arc<str>>,
    pub user_default_note: Option<Arc<str>>,
    pub former_default_note: Option<Arc<str>>,
    pub goal_objective: Option<Arc<str>>,
    pub goal_continuation: Option<Arc<str>>,
    pub eventhub_entry: Option<Arc<str>>,
    pub eventhub_tool: Option<Arc<str>>,
    pub scheduler_description: Option<Arc<str>>,
}

#[derive(Clone)]
pub struct RunSettings {
    pub overrides: Overrides,
    pub model_config: Option<PathBuf>,
    pub unix_path: Option<PathBuf>,
    pub defaults: Option<PathBuf>,
    pub node: Option<PathBuf>,
    pub js_runtime: Option<PathBuf>,
    pub boundary: Option<dim_agent_capabilities::workspace_tools::FileToolBoundary>,
    pub plugin_tools: bool,
    pub stall_cleanup: bool,
    pub cleanup_budget_ms: Option<u64>,
    pub stall_export: Option<String>,
    pub judge_budget_ms: Option<u64>,
}

impl Default for RunSettings {
    fn default() -> Self {
        Self {
            overrides: Overrides::default(),
            model_config: None,
            unix_path: None,
            defaults: None,
            node: None,
            js_runtime: None,
            boundary: None,
            plugin_tools: true,
            stall_cleanup: false,
            cleanup_budget_ms: None,
            stall_export: None,
            judge_budget_ms: None,
        }
    }
}

impl RunSettings {
    pub fn database(&self, home: &Path) -> PathBuf {
        if self.model_config.is_some() {
            home.join("dimcode.sqlite")
        } else {
            home.join("rust").join("dimcode.sqlite")
        }
    }
}

pub fn scratch(label: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("dim-xtask-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir.canonicalize()?)
}

pub async fn serve_product(
    dir: &Path,
    observe: impl FnOnce(&mut AgentBuilder),
) -> Result<RunningServer> {
    serve_home(
        &dir.join("home"),
        dir,
        dir.join("command-output"),
        RunSettings::default(),
        observe,
    )
    .await
}

pub async fn serve_home(
    home: &Path,
    cwd: &Path,
    output_root: PathBuf,
    run: RunSettings,
    observe: impl FnOnce(&mut AgentBuilder),
) -> Result<RunningServer> {
    let home = home.to_path_buf();
    for name in ["scheduler", "eventhub", "workflow"] {
        let mut directory = std::fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(home.join(name))?;
    }
    let product = run.model_config.is_none();
    let mut config = ServerConfig {
        websocket_address: Some(([127, 0, 0, 1], 0).into()),
        unix_path: run.unix_path.clone(),
        product_home: product.then(|| home.clone()),
        target_home: Some(if product {
            home.join("rust")
        } else {
            home.clone()
        }),
        plugin_tools: run.plugin_tools,
        startup_timeout: Duration::from_secs(60),
        ..Default::default()
    };
    config.platform_home = Some(home.clone());
    config.workspace_boundary = run.boundary.clone();
    config.session_defaults.cwd = cwd.to_string_lossy().into_owned();
    dim_app_server::cli::product_session_defaults(&mut config.session_defaults);
    if let Some(defaults) = &run.defaults {
        let defaults = std::fs::canonicalize(defaults)
            .map_err(|error| format!("default plugins {}: {error}", defaults.display()))?;
        let node = run
            .node
            .clone()
            .ok_or("the default plugins need DIM_TEST_NODE")?;
        let js_runtime = run
            .js_runtime
            .clone()
            .ok_or("the default plugins need DIM_TEST_JS_RUNTIME")?;
        config.plugin_defaults = Some(defaults.clone());
        config.plugin_files = Some(home.clone());
        config.session_typescript = Some(SessionTypeScriptConfig {
            node,
            js_runtime,
            anchor: defaults,
            python: None,
            acquire: None,
            rows: vec![],
        });
        config.plugin_configs = run.overrides.plugin_configs.clone();
    }
    let summary = ProductSummaryStrategyConfig {
        system_prompt: run.overrides.summary_prompt.clone(),
        ..Default::default()
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_session_title::install(&mut builder);
    dim_codemode::install(&mut builder);
    config.output_root = Some(output_root.clone());
    defaults::install_local_execution_with(
        &mut builder,
        ModelProviderPlugin::process,
        WorkspaceToolsConfig {
            boundary: run.boundary.clone(),
            output_root,
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig {
            description: run.overrides.branch_description.clone(),
            roster_closing: run.overrides.roster_closing.clone(),
            default_note: run.overrides.default_note.clone(),
            user_default_note: run.overrides.user_default_note.clone(),
            former_default_note: run.overrides.former_default_note.clone(),
            max_open_lines: None,
        },
        PromptSourcesConfig {
            base: run.overrides.base_prompt.clone(),
            ..Default::default()
        },
    );
    dim_app_server::permission_rules::install(&mut builder);
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))));
    match run.model_config {
        Some(path) => {
            let (models, profile) = dim_app_server::cli::model_profile(&path)?;
            config.daemon_profile = profile;
            config.model_catalog = Some(models.clone());
            config.session_defaults.model = ModelSelection {
                provider_id: models.default_model().provider_id.clone(),
                model_id: models.default_model().model_id.clone(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            };
            defaults::install_compaction(&mut builder, models.clone(), summary);
            dim_agent_aimux::install(&mut builder);
        }
        None => {
            defaults::install_compaction(&mut builder, Arc::new(ProductContextModel), summary);
            builder.require_feature(
                Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                    Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
                }),
            );
        }
    }
    dim_modality::install(&mut builder);
    dim_image_understanding::install(&mut builder);
    dim_agent_capabilities::prompt_suggestion::install(&mut builder);
    dim_app_server::collaboration::install(&mut builder);
    dim_agent_questions::install(&mut builder);
    let mut scheduler = dim_agent_scheduler::SchedulerTexts::default();
    if let Some(description) = &run.overrides.scheduler_description {
        scheduler.description = description.to_string();
    }
    dim_agent_scheduler::install_with(&mut builder, scheduler)?;
    dim_workflow::install(&mut builder, Some(home.clone()));
    let mut event_hub = dim_event_hub::EventHubTexts::default();
    if let Some(entry) = &run.overrides.eventhub_entry {
        event_hub.entry = entry.to_string();
    }
    if let Some(tool) = &run.overrides.eventhub_tool {
        event_hub.tool = tool.to_string();
    }
    dim_event_hub::install_with(&mut builder, event_hub);
    let mut texts = dim_goal::GoalTexts::default();
    if let Some(objective) = &run.overrides.goal_objective {
        texts.objective = objective.to_string();
    }
    if let Some(continuation) = &run.overrides.goal_continuation {
        texts.continuation = continuation.to_string();
    }
    dim_goal::install_with(&mut builder, texts);
    dim_report::install(&mut builder);
    observe(&mut builder);
    Ok(serve(builder, config).await?)
}

pub async fn graph() -> Result<Value> {
    let dir = scratch("server")?;
    let server = serve_product(&dir, |_| {}).await?;
    let mut snapshot = process_layer(server.diagnostics());
    let mut ids: Vec<_> = snapshot.plugins.iter().map(|plugin| plugin.id).collect();
    ids.sort_unstable();
    let graph_id = |mut id: rutis::host::PluginId| {
        id.0 = ids
            .binary_search(&id)
            .expect("provider in the process graph") as u64
            + 1;
        id
    };
    for plugin in &mut snapshot.plugins {
        plugin.id = graph_id(plugin.id);
        plugin.parent = plugin.parent.map(graph_id);
        for dep in &mut plugin.resolved_dependencies {
            dep.provider = graph_id(dep.provider);
        }
        for read in &mut plugin.accesses {
            read.provider = read.provider.map(graph_id);
        }
    }
    for binding in &mut snapshot.bindings {
        binding.provider = graph_id(binding.provider);
    }
    let graph = crate::diagnostics(snapshot, &[]);
    server.shutdown();
    server.join().await?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(graph)
}

pub fn process_layer(mut snapshot: RuntimeDiagnostics) -> RuntimeDiagnostics {
    let parents: BTreeMap<_, _> = snapshot
        .plugins
        .iter()
        .map(|plugin| (plugin.id, plugin.parent))
        .collect();
    let agents: Vec<_> = snapshot
        .plugins
        .iter()
        .filter(|plugin| plugin.name == "AgentScope")
        .filter_map(|plugin| plugin.parent)
        .collect();
    let inside = |mut id| loop {
        if agents.contains(&id) {
            return true;
        }
        match parents.get(&id).copied().flatten() {
            Some(parent) => id = parent,
            None => return false,
        }
    };
    snapshot.plugins.retain(|plugin| !inside(plugin.id));
    let members: Vec<_> = snapshot.plugins.iter().map(|plugin| plugin.id).collect();
    snapshot
        .bindings
        .retain(|binding| members.contains(&binding.provider));
    snapshot
}

pub fn write(out: &Path, graph: Value) -> Result<()> {
    let out = out.join("app-server");
    std::fs::create_dir_all(&out)?;
    let graphs = BTreeMap::from([("process", graph)]);
    std::fs::write(
        out.join("services.json"),
        serde_json::to_string_pretty(&graphs)? + "\n",
    )?;
    let mermaid = crate::mermaid(&graphs);
    std::fs::write(out.join("services.mmd"), &mermaid)?;
    std::fs::write(
        out.join("services.md"),
        format!(
            "# App Server 进程组合\n\n由 `serve` 以产品配置（`--product-home`）真实装配生成，只含进程层，不含 Agent 实例。重新生成：`cargo run -p xtask -- graph`。\n\n```mermaid\n{mermaid}```\n"
        ),
    )?;
    Ok(())
}
