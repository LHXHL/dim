use dim_agent_capabilities::{
    context::model::ProductContextModel,
    context::summary_strategy::ProductSummaryStrategyConfig,
    defaults,
    defaults::adapters::DefaultPrepareModelPlugin,
    history::HistoryRenderer,
    host::{IdentityContext, PrepareContextHost},
    model_provider::ModelProviderPlugin,
    prompt::sources::PromptSourcesConfig,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::{AgentBuilder, AgentConfig, Feature, SessionConfig, SessionLines};
use dim_agent_types::{ModelSelection, ROOT_BRANCH_ID};
use dim_app_server::{
    RunningServer, ServerConfig, plugin_manager::session_typescript::SessionTypeScriptConfig, serve,
};
use rutis::host::{FiberState, InstanceId, PluginId, diagnostics::RuntimeDiagnostics};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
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
    pub boundary: Option<dim_agent_capabilities::host_platform::FileToolBoundary>,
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
    config.platform_home = Some(
        run.boundary
            .as_ref()
            .map(|boundary| boundary.home.clone())
            .unwrap_or_else(|| home.clone()),
    );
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
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::plugin_manager::hooks_settings::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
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
    dim_agent_capabilities::agent_loop::prompt_suggestion::install(&mut builder);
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

pub async fn graph() -> Result<BTreeMap<&'static str, Value>> {
    let dir = scratch("server")?;
    let result = graph_in(&dir).await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

struct LiveAssembly {
    full: RuntimeDiagnostics,
    process: RuntimeDiagnostics,
    session: RuntimeDiagnostics,
    branch: RuntimeDiagnostics,
}

const DIAGNOSTICS_SETTLE_TIMEOUT: Duration = Duration::from_secs(30);
const DIAGNOSTICS_POLL_INTERVAL: Duration = Duration::from_millis(25);

fn snapshot_states(diagnostics: &RuntimeDiagnostics) -> BTreeMap<PluginId, FiberState> {
    diagnostics
        .plugins
        .iter()
        .map(|plugin| (plugin.id, plugin.state))
        .collect()
}

fn describe_inactive(label: &str, diagnostics: &RuntimeDiagnostics) -> String {
    let inactive: Vec<String> = diagnostics
        .plugins
        .iter()
        .filter(|plugin| plugin.state != FiberState::Active)
        .map(|plugin| match &plugin.error {
            Some(error) => {
                format!(
                    "{}#{} ({:?}: {error})",
                    plugin.name, plugin.id.0, plugin.state
                )
            }
            None => format!("{}#{} ({:?})", plugin.name, plugin.id.0, plugin.state),
        })
        .collect();
    format!("{label} has inactive plugins: {}", inactive.join(", "))
}

async fn wait_for_settled<F>(label: &str, mut capture: F) -> Result<Vec<RuntimeDiagnostics>>
where
    F: FnMut() -> Result<Vec<(&'static str, RuntimeDiagnostics)>>,
{
    let deadline = tokio::time::Instant::now() + DIAGNOSTICS_SETTLE_TIMEOUT;
    let mut previous: Option<Vec<BTreeMap<PluginId, FiberState>>> = None;
    loop {
        let snapshots = capture()?;
        if let Some((scope, diagnostics)) = snapshots.iter().find(|(_, diagnostics)| {
            diagnostics
                .plugins
                .iter()
                .any(|plugin| plugin.state == FiberState::Failed)
        }) {
            return Err(describe_inactive(&format!("{label} ({scope})"), diagnostics).into());
        }
        let all_active = snapshots.iter().all(|(_, diagnostics)| {
            diagnostics
                .plugins
                .iter()
                .all(|plugin| plugin.state == FiberState::Active)
        });
        if all_active {
            let current: Vec<BTreeMap<PluginId, FiberState>> = snapshots
                .iter()
                .map(|(_, diagnostics)| snapshot_states(diagnostics))
                .collect();
            if previous.as_ref() == Some(&current) {
                return Ok(snapshots
                    .into_iter()
                    .map(|(_, diagnostics)| diagnostics)
                    .collect());
            }
            previous = Some(current);
        } else {
            previous = None;
        }
        if tokio::time::Instant::now() >= deadline {
            let details: Vec<String> = snapshots
                .iter()
                .filter(|(_, diagnostics)| {
                    diagnostics
                        .plugins
                        .iter()
                        .any(|plugin| plugin.state != FiberState::Active)
                })
                .map(|(scope, diagnostics)| {
                    describe_inactive(&format!("{label} ({scope})"), diagnostics)
                })
                .collect();
            let reason = if details.is_empty() {
                format!("{label} diagnostics did not stabilize before timeout")
            } else {
                details.join("; ")
            };
            return Err(reason.into());
        }
        tokio::time::sleep(DIAGNOSTICS_POLL_INTERVAL).await;
    }
}

async fn capture_live(dir: &Path) -> Result<LiveAssembly> {
    let server = serve_product(dir, |_| {}).await?;
    let assembly = async {
        wait_for_settled("before create_session", || {
            Ok(vec![("server", server.diagnostics())])
        })
        .await?;
        let agent = server
            .agent()
            .ok_or("the product profile has no default Agent")?;
        let session = agent
            .create_session(
                SessionConfig {
                    cwd: dir.to_string_lossy().into_owned(),
                    tools: None,
                    ..Default::default()
                },
                Default::default(),
            )
            .await?;
        let mut settled = wait_for_settled("after create_session", || {
            Ok(vec![
                ("server", server.diagnostics()),
                ("session", session.diagnostics()?),
                ("branch", session.branch_diagnostics(ROOT_BRANCH_ID)?),
            ])
        })
        .await?;
        let branch_diagnostics = settled.pop().expect("branch diagnostics");
        let session_diagnostics = settled.pop().expect("session diagnostics");
        let full = settled.pop().expect("server diagnostics");
        let process = process_layer(full.clone());
        session.close().await?;
        Ok::<_, Box<dyn std::error::Error>>(LiveAssembly {
            full,
            process,
            session: session_diagnostics,
            branch: branch_diagnostics,
        })
    }
    .await;
    server.shutdown();
    server.join().await?;
    assembly
}

async fn graph_in(dir: &Path) -> Result<BTreeMap<&'static str, Value>> {
    let live = capture_live(dir).await?;
    build_three_layer_graph(&live.full, live.process, live.session, live.branch)
}

fn scope_instance(diagnostics: &RuntimeDiagnostics, name: &str) -> Result<InstanceId> {
    let scope = diagnostics
        .plugins
        .iter()
        .find(|plugin| plugin.name == name)
        .ok_or_else(|| format!("missing scope plugin {name}"))?;
    diagnostics
        .plugins
        .iter()
        .find(|plugin| Some(plugin.id) == scope.parent)
        .map(|plugin| plugin.instance)
        .ok_or_else(|| format!("missing scope group for {name}").into())
}

fn build_three_layer_graph(
    full: &RuntimeDiagnostics,
    mut process: RuntimeDiagnostics,
    mut session: RuntimeDiagnostics,
    mut branch: RuntimeDiagnostics,
) -> Result<BTreeMap<&'static str, Value>> {
    let mut scopes = vec![
        (scope_instance(&session, "SessionScope")?, "session"),
        (scope_instance(&branch, "BranchScope")?, "branch"),
    ];
    if let Ok(agent_instance) = scope_instance(full, "AgentScope") {
        scopes.push((agent_instance, "agent"));
    }

    let mut plugin_meta: BTreeMap<PluginId, (Option<PluginId>, String)> = BTreeMap::new();
    let mut provided_services: BTreeMap<PluginId, BTreeSet<String>> = BTreeMap::new();
    let mut resolved_services: BTreeMap<PluginId, BTreeSet<String>> = BTreeMap::new();
    for snapshot in [full, &process, &session, &branch] {
        for plugin in &snapshot.plugins {
            plugin_meta
                .entry(plugin.id)
                .or_insert_with(|| (plugin.parent, plugin.name.clone()));
            let entry = resolved_services.entry(plugin.id).or_default();
            for dep in &plugin.resolved_dependencies {
                entry.insert(crate::describe_key(&dep.key, &scopes));
            }
        }
        for binding in &snapshot.bindings {
            provided_services
                .entry(binding.provider)
                .or_default()
                .insert(crate::describe_key(&binding.key, &scopes));
        }
    }

    let structural_key = |id: PluginId| {
        let mut chain = Vec::new();
        let mut current = Some(id);
        let mut seen = BTreeSet::new();
        while let Some(node) = current {
            if !seen.insert(node) {
                break;
            }
            if let Some((parent, name)) = plugin_meta.get(&node) {
                chain.push(name.clone());
                current = *parent;
            } else {
                break;
            }
        }
        chain.reverse();
        let provided: Vec<String> = provided_services
            .get(&id)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        let resolved: Vec<String> = resolved_services
            .get(&id)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        (chain, provided, resolved)
    };

    let order_bucket = |label: &str, ids: BTreeSet<PluginId>| -> Result<Vec<PluginId>> {
        let mut keyed: Vec<_> = ids.into_iter().map(|id| (structural_key(id), id)).collect();
        keyed.sort_by(|(left, _), (right, _)| left.cmp(right));
        for pair in keyed.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Err(format!(
                    "ambiguous structural key in {label} layer between plugin {} and plugin {}: {:?}",
                    pair[0].1.0, pair[1].1.0, pair[0].0
                )
                .into());
            }
        }
        Ok(keyed.into_iter().map(|(_, id)| id).collect())
    };

    let mut id_map: BTreeMap<PluginId, PluginId> = BTreeMap::new();
    let mut next_id: u64 = 1;
    for (layer, snapshot) in [
        ("process", &process),
        ("session", &session),
        ("branch", &branch),
    ] {
        let layer_ids: BTreeSet<PluginId> =
            snapshot.plugins.iter().map(|plugin| plugin.id).collect();
        for id in order_bucket(layer, layer_ids)? {
            id_map.entry(id).or_insert_with(|| {
                let assigned = PluginId(next_id);
                next_id += 1;
                assigned
            });
        }
    }

    let mut referenced = BTreeSet::new();
    for snapshot in [&process, &session, &branch] {
        for plugin in &snapshot.plugins {
            if let Some(parent) = plugin.parent {
                referenced.insert(parent);
            }
            for dep in &plugin.resolved_dependencies {
                referenced.insert(dep.provider);
            }
            for read in &plugin.accesses {
                if let Some(provider) = read.provider {
                    referenced.insert(provider);
                }
            }
        }
        for binding in &snapshot.bindings {
            referenced.insert(binding.provider);
        }
    }
    let external_ids: BTreeSet<PluginId> = referenced
        .into_iter()
        .filter(|id| !id_map.contains_key(id))
        .collect();
    for id in order_bucket("external", external_ids)? {
        id_map.insert(id, PluginId(next_id));
        next_id += 1;
    }

    let remap = |snapshot: &mut RuntimeDiagnostics| {
        let map_id = |id: PluginId| *id_map.get(&id).expect("mapped plugin id");
        for plugin in &mut snapshot.plugins {
            plugin.id = map_id(plugin.id);
            plugin.parent = plugin.parent.map(map_id);
            for dep in &mut plugin.resolved_dependencies {
                dep.provider = map_id(dep.provider);
            }
            for read in &mut plugin.accesses {
                read.provider = read.provider.map(map_id);
            }
        }
        snapshot.plugins.sort_by_key(|plugin| plugin.id);
        for binding in &mut snapshot.bindings {
            binding.provider = map_id(binding.provider);
        }
    };
    remap(&mut process);
    remap(&mut session);
    remap(&mut branch);

    Ok(BTreeMap::from([
        ("process", crate::diagnostics(process, &scopes)),
        ("session", crate::diagnostics(session, &scopes)),
        ("branch", crate::diagnostics(branch, &scopes)),
    ]))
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

pub fn write(out: &Path, graphs: &BTreeMap<&'static str, Value>) -> Result<()> {
    let out = out.join("app-server");
    std::fs::create_dir_all(&out)?;
    std::fs::write(
        out.join("services.json"),
        serde_json::to_string_pretty(graphs)? + "\n",
    )?;
    let mermaid = crate::mermaid(graphs);
    std::fs::write(out.join("services.mmd"), &mermaid)?;
    std::fs::write(
        out.join("services.md"),
        format!(
            "# App Server 产品三层组合\n\n由 `serve` 以产品配置（`--product-home`）真实装配生成，包含 `process`、`session`、`branch` 三层依赖关系与统一节点编号。重新生成：`cargo run -p xtask -- graph`。\n\n```mermaid\n{mermaid}```\n"
        ),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin_label(value: &Value) -> Option<String> {
        let name = value.get("name")?.as_str()?;
        match value.get("id").and_then(Value::as_u64) {
            Some(id) => Some(format!("{name}#{id}")),
            None => Some(name.to_owned()),
        }
    }

    fn array_index_segment(path: &str, index: usize, left: &Value, right: &Value) -> String {
        if path.ends_with(".plugins") {
            match (plugin_label(left), plugin_label(right)) {
                (Some(left), Some(right)) if left == right => format!("[{index} {left}]"),
                (Some(left), Some(right)) => format!("[{index} {left} vs {right}]"),
                (Some(label), None) | (None, Some(label)) => format!("[{index} {label}]"),
                (None, None) => format!("[{index}]"),
            }
        } else {
            format!("[{index}]")
        }
    }

    fn first_json_difference(left: &Value, right: &Value, path: &str) -> Option<String> {
        match (left, right) {
            (Value::Object(left), Value::Object(right)) => {
                for key in left
                    .keys()
                    .chain(right.keys().filter(|key| !left.contains_key(*key)))
                {
                    match (left.get(key), right.get(key)) {
                        (Some(left), Some(right)) => {
                            if let Some(found) =
                                first_json_difference(left, right, &format!("{path}.{key}"))
                            {
                                return Some(found);
                            }
                        }
                        (left, right) => {
                            return Some(format!("{path}.{key}: {left:?} vs {right:?}"));
                        }
                    }
                }
                None
            }
            (Value::Array(left), Value::Array(right)) => {
                if left.len() != right.len() {
                    return Some(format!(
                        "{path}: {} entries vs {} entries ({} vs {})",
                        left.len(),
                        right.len(),
                        Value::Array(left.clone()),
                        Value::Array(right.clone()),
                    ));
                }
                left.iter()
                    .zip(right)
                    .enumerate()
                    .find_map(|(index, (left, right))| {
                        let segment = array_index_segment(path, index, left, right);
                        first_json_difference(left, right, &format!("{path}{segment}"))
                    })
            }
            (left, right) if left != right => Some(format!("{path}: {left} vs {right}")),
            _ => None,
        }
    }

    #[tokio::test]
    async fn product_three_layer_graph_unifies_ids_and_is_deterministic() {
        let dir_a = scratch("server-graph-a").unwrap();
        let dir_b = scratch("server-graph-b").unwrap();

        let live_a = capture_live(&dir_a).await.unwrap();
        let raw_process_host_platform = live_a
            .process
            .plugins
            .iter()
            .find(|plugin| {
                live_a.process.bindings.iter().any(|binding| {
                    binding.provider == plugin.id
                        && binding.key.describe()
                            == "dim_agent_capabilities::host_platform::HostPlatform"
                })
            })
            .expect("live process layer provides HostPlatform")
            .name
            .clone();
        let raw_workspace_tools_dep = live_a
            .session
            .plugins
            .iter()
            .find(|plugin| plugin.name == "WorkspaceTools")
            .and_then(|plugin| {
                plugin.resolved_dependencies.iter().find(|dep| {
                    dep.key.describe() == "dim_agent_capabilities::host_platform::HostPlatform"
                })
            })
            .expect("live session WorkspaceTools resolves HostPlatform");
        assert!(
            live_a
                .process
                .plugins
                .iter()
                .any(|plugin| plugin.id == raw_workspace_tools_dep.provider),
            "live runtime diagnostic places HostPlatform provider in process layer"
        );

        let graphs_a =
            build_three_layer_graph(&live_a.full, live_a.process, live_a.session, live_a.branch)
                .unwrap();
        let graphs_b = graph_in(&dir_b).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);

        let json_a = serde_json::to_string_pretty(&graphs_a).unwrap();
        let json_b = serde_json::to_string_pretty(&graphs_b).unwrap();
        if json_a != json_b {
            let left: Value = serde_json::from_str(&json_a).unwrap();
            let right: Value = serde_json::from_str(&json_b).unwrap();
            panic!(
                "product 3-layer JSON must be deterministic across isolated directories: {}",
                first_json_difference(&left, &right, "$")
                    .unwrap_or_else(|| "serialized text differs".into())
            );
        }
        let mermaid_a = crate::mermaid(&graphs_a);
        let mermaid_b = crate::mermaid(&graphs_b);
        if mermaid_a != mermaid_b {
            let line = mermaid_a
                .lines()
                .zip(mermaid_b.lines())
                .position(|(left, right)| left != right);
            panic!(
                "product 3-layer Mermaid must be deterministic across isolated directories: first differing line {line:?}"
            );
        }
        assert!(
            json_a.contains("@session") && json_a.contains("@branch"),
            "session and branch scopes must be named in serialized service keys"
        );

        let mut layer_of_id: BTreeMap<u64, (&'static str, String)> = BTreeMap::new();
        for layer in ["process", "session", "branch"] {
            let plugins = graphs_a[layer]["plugins"]
                .as_array()
                .expect("layer has plugins array");
            assert!(!plugins.is_empty(), "layer {layer} must not be empty");
            assert!(
                mermaid_a.contains(&format!("  subgraph {layer}[\"{layer}\"]\n")),
                "mermaid must render subgraph {layer}"
            );
            for plugin in plugins {
                let id = plugin["id"].as_u64().unwrap();
                let name = plugin["name"].as_str().unwrap().to_owned();
                let prev = layer_of_id.insert(id, (layer, name.clone()));
                assert!(
                    prev.is_none(),
                    "plugin id {id} ({name} in {layer}) collided with {prev:?}"
                );
                assert!(
                    mermaid_a.contains(&format!("    p{id}[\"{}\"]\n", name.replace('"', "'"))),
                    "mermaid must declare node p{id} ({name})"
                );
                for read in plugin["reads"].as_array().unwrap() {
                    assert_ne!(
                        read["provider"].as_u64(),
                        Some(id),
                        "plugin {name}#{id} in {layer} must not record self-reads in graph output: {read}"
                    );
                }
            }
        }

        let verify_cross_layer =
            |consumer_layer: &str,
             consumer_name: &str,
             service: &str,
             expected_provider_layer: &str,
             expected_provider_name: Option<&str>| {
                let consumer = graphs_a[consumer_layer]["plugins"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|plugin| plugin["name"].as_str() == Some(consumer_name))
                    .unwrap_or_else(|| {
                        panic!("missing consumer {consumer_name} in {consumer_layer}")
                    });
                let consumer_id = consumer["id"].as_u64().unwrap();
                let edge = consumer["resolved"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|dep| dep["service"].as_str() == Some(service))
                    .unwrap_or_else(|| {
                        panic!("{consumer_name} missing resolved dependency on {service}")
                    });
                let provider_id = edge["provider"].as_u64().unwrap();
                let (provider_layer, provider_name) = layer_of_id
                    .get(&provider_id)
                    .expect("provider id must belong to a layer in the unified graph");
                assert_eq!(*provider_layer, expected_provider_layer);
                if let Some(expected_name) = expected_provider_name {
                    assert_eq!(provider_name, expected_name);
                }
                assert!(
                    graphs_a[expected_provider_layer]["bindings"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|binding| {
                            binding["provider"].as_u64() == Some(provider_id)
                                && binding["service"].as_str() == Some(service)
                        }),
                    "provider p{provider_id} ({provider_name}) must bind {service} in {expected_provider_layer}"
                );
                let mermaid_edge = format!(
                    "  p{provider_id} -->|\"{}\"| p{consumer_id}\n",
                    service.replace('"', "'")
                );
                assert!(
                    mermaid_a.contains(&mermaid_edge),
                    "cross-layer edge missing from Mermaid: {mermaid_edge}"
                );
            };

        verify_cross_layer(
            "session",
            "WorkspaceTools",
            "dim_agent_capabilities::host_platform::HostPlatform",
            "process",
            Some(&raw_process_host_platform),
        );
        verify_cross_layer(
            "branch",
            "ToolExecutor",
            "dim_agent_capabilities::tool_registry::ToolRegistry@session",
            "session",
            None,
        );
    }
}
