use super::*;

pub(crate) struct State {
    pub(in crate::plugin_manager) record_path: PathBuf,
    pub(in crate::plugin_manager) dirs: PluginsDir,
    files: Option<PathBuf>,
    pub(in crate::plugin_manager) defaults: Defaults,
    configs: BTreeMap<String, Value>,
    pub(in crate::plugin_manager) record: Mutex<Record>,
    pub(crate) refusals: Arc<Mutex<BTreeMap<(String, Kind), OwnRefusal>>>,
    pub(in crate::plugin_manager) builtins: OnceLock<BTreeSet<String>>,
    pub(in crate::plugin_manager) catalog: OnceLock<ServiceCatalog>,
    pub(in crate::plugin_manager) applying: tokio::sync::Mutex<()>,
    pub(in crate::plugin_manager) fs: tokio::sync::Mutex<()>,
    pub(in crate::plugin_manager) update_errors: Mutex<BTreeMap<String, PluginError>>,
    content_started: AtomicBool,
    content_ready: tokio::sync::Notify,
    pub(in crate::plugin_manager) reacquire_started: AtomicBool,
}

pub(crate) struct StartupLayer {
    pub patches: Vec<Patch>,
    pub off: Vec<String>,
    pub locked: Vec<String>,
}

impl State {
    pub fn read(
        home: &Path,
        files: Option<&Path>,
        defaults: Option<&Path>,
        configs: &BTreeMap<String, Value>,
        catalog: &mut ServiceCatalog,
    ) -> Result<Arc<Self>, String> {
        let record_path = home.join("plugins.json");
        let record = Record::read(&record_path).map_err(|e| e.to_string())?;
        let mut defaults = match defaults {
            Some(path) => Defaults::read(path)?,
            None => Defaults::default(),
        };
        for (name, dir) in &mut defaults.plugins {
            *dir = std::fs::canonicalize(&*dir)
                .map_err(|error| format!("default plugin {name} at {}: {error}", dir.display()))?;
        }
        let dirs = PluginsDir::new(home);
        let keep: Vec<PathBuf> = record
            .installed
            .iter()
            .map(|entry| entry.dir.clone())
            .collect();
        dirs.clean(&keep);
        let none = BTreeSet::new();
        for name in names(&record, &defaults, &none) {
            let Some(used) = using(&record, &defaults, &none, &name) else {
                continue;
            };
            let Some(dir) = dir_of(&record, &defaults, &name, &used) else {
                continue;
            };
            if let Ok(Manifest {
                code: Some(code), ..
            }) = manifest_used(&record, &used, &dir)
            {
                register_names(catalog, &code);
            }
        }
        Ok(Arc::new(Self {
            record_path,
            dirs,
            files: files.map(Path::to_owned),
            defaults,
            configs: configs.clone(),
            record: Mutex::new(record),
            refusals: Arc::new(Mutex::new(BTreeMap::new())),
            builtins: OnceLock::new(),
            catalog: OnceLock::new(),
            applying: tokio::sync::Mutex::new(()),
            fs: tokio::sync::Mutex::new(()),
            update_errors: Mutex::new(BTreeMap::new()),
            content_started: AtomicBool::new(false),
            content_ready: tokio::sync::Notify::new(),
            reacquire_started: AtomicBool::new(false),
        }))
    }

    pub fn layer(
        &self,
        builtins: BTreeSet<String>,
        catalog: ServiceCatalog,
    ) -> Result<StartupLayer, String> {
        for name in self.defaults.optional.keys() {
            if builtins.contains(name) {
                return Err(format!(
                    "optional plugin {name} is also a built-in plugin's name"
                ));
            }
        }
        let mut locked_rows = Vec::new();
        for name in &self.defaults.locked {
            if self.defaults.plugins.contains_key(name) && !builtins.contains(name) {
                locked_rows.push(row_id(name));
            } else if !builtins.contains(name) {
                return Err(format!("locked plugin {name} is not part of this build"));
            }
        }
        let _ = self.builtins.set(builtins);
        let _ = self.catalog.set(catalog);
        let record = self.record.lock().unwrap().clone();
        let (patches, off, _) = self.derive(&record);
        Ok(StartupLayer {
            patches,
            off,
            locked: locked_rows,
        })
    }

    pub(in crate::plugin_manager) fn config_of(&self, name: &str, config: &Value) -> Value {
        let mut config = config.clone();
        if let Some(patch) = self.configs.get(name) {
            merge(&mut config, patch);
        }
        config
    }

    pub(in crate::plugin_manager) fn derive(
        &self,
        record: &Record,
    ) -> (Vec<Patch>, Vec<String>, Vec<String>) {
        let builtins = self.builtins.get().expect("set at startup");
        let catalog = self.catalog.get().expect("set at startup");
        let mut rows = Vec::new();
        let mut patches = Vec::new();
        let mut off = Vec::new();
        let mut unreadable = Vec::new();
        for name in names(record, &self.defaults, builtins) {
            let used = using(record, &self.defaults, builtins, &name);
            if builtins.contains(&name) && used != Some(Use::Builtin) {
                patches.push(Patch {
                    id: Some(name.clone()),
                    overrides: [("disabled".to_owned(), Value::Bool(true))]
                        .into_iter()
                        .collect(),
                    ..Default::default()
                });
                off.push(name.clone());
            }
            let Some(dir) = used
                .as_ref()
                .and_then(|used| dir_of(record, &self.defaults, &name, used))
            else {
                continue;
            };
            let used = used.as_ref().expect("a plugin in use has a directory");
            match manifest_used(record, used, &dir) {
                Ok(Manifest {
                    name: manifest_name,
                    code: Some(code),
                    ..
                }) if missing_instance_names(catalog, &code).is_empty() => {
                    self.provide_data_dir(&name, used);
                    let id = own_id(&name, used).expect("not a built-in");
                    if code.runtime == record::CodeRuntime::Python
                        && let Err(error) = self.dirs.python_link(&python_package(id), &dir)
                    {
                        tracing::warn!(%name, %error, "Python plugin link refused");
                    }
                    if let Some(runtime_row) = runtime_row_value(&name, &dir, &code) {
                        rows.push(runtime_row);
                    }
                    let config = self.config_of(&name, &code.config);
                    rows.push(row_value(&name, id, &dir, &manifest_name, &code, config));
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%name, %error, "plugin manifest unreadable");
                    if let Some(plugin) = own_id(&name, used) {
                        unreadable.push(plugin.to_owned());
                    }
                }
            }
        }
        patches.insert(
            0,
            Patch {
                insert: Some(rows),
                ..Default::default()
            },
        );
        (patches, off, unreadable)
    }
}
impl State {
    pub(crate) async fn startup_content(&self, owners: &Owners) {
        self.reconcile_content(owners, &CONTENT).await;
        self.content_started.store(true, Ordering::Release);
        self.content_ready.notify_one();
    }

    pub(in crate::plugin_manager) async fn after_content_start(&self) {
        loop {
            let ready = self.content_ready.notified();
            if self.content_started.load(Ordering::Acquire) {
                return;
            }
            ready.await;
        }
    }

    pub(in crate::plugin_manager) async fn reconcile_content(
        &self,
        owners: &Owners,
        kinds: &[Kind],
    ) {
        let record = self.record.lock().unwrap().clone();
        let builtins = self.builtins.get().expect("set at startup");
        let mut in_use = BTreeSet::new();
        for name in names(&record, &self.defaults, builtins) {
            let Some(used @ (Use::Default | Use::Installed(_))) =
                using(&record, &self.defaults, builtins, &name)
            else {
                continue;
            };
            let Some(dir) = dir_of(&record, &self.defaults, &name, &used) else {
                continue;
            };
            let plugin = own_id(&name, &used).expect("not a built-in").to_owned();
            match Manifest::read(&dir) {
                Ok(manifest) => {
                    let mut outcome = Outcome::default();
                    owners
                        .register(&plugin, &dir, &manifest, kinds, &mut outcome)
                        .await;
                    log_refused(&plugin, &outcome);
                    in_use.insert(plugin);
                }
                Err(error) => {
                    tracing::warn!(%name, %error, "plugin manifest unreadable");
                    let _ = owners.withdraw(&plugin, kinds).await;
                }
            }
        }
        for plugin in owners.held(kinds).await {
            if !in_use.contains(&plugin) {
                let _ = owners.withdraw(&plugin, kinds).await;
            }
        }
    }

    pub(in crate::plugin_manager) fn provide_data_dir(&self, name: &str, used: &Use) {
        let (Some(root), Some(id)) = (&self.files, own_id(name, used)) else {
            return;
        };
        if let Err(error) = acquire::check_id(id) {
            tracing::warn!(%name, %error, "no plugin data directory");
            return;
        }
        let dir = root.join(id);
        let result = match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
                match std::fs::canonicalize(&dir) {
                    Ok(resolved) if resolved == dir => Ok(()),
                    _ => Err("it leaves the plugin files root".to_owned()),
                }
            }
            Ok(_) => Err("it exists and is not a directory".to_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                private_dir(&dir).map_err(|error| error.to_string())
            }
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = result {
            tracing::warn!(dir = %dir.display(), %error, "plugin data directory refused");
        }
    }
}

pub(in crate::plugin_manager) fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

pub(in crate::plugin_manager) fn register_names(catalog: &mut ServiceCatalog, code: &record::Code) {
    for (service, group) in &code.instance_names {
        if matches!(
            dim_agent_runtime::names::registered_key(catalog, service),
            Err(LoaderError::UnknownService(_))
        ) {
            catalog.register_shared_instance(service, group.as_str().unwrap_or_default());
        }
    }
    for service in code.provides.keys() {
        if let Err(LoaderError::UnknownService(_)) =
            dim_agent_runtime::names::registered_key(catalog, service)
        {
            catalog.register_shared(service);
        }
    }
}

pub(in crate::plugin_manager) fn missing_instance_names(
    catalog: &ServiceCatalog,
    code: &record::Code,
) -> Vec<String> {
    code.instance_names
        .iter()
        .filter(|(service, group)| {
            !matches!(
                dim_agent_runtime::names::registered_key(catalog, service),
                Err(LoaderError::OutsideInstance { group: held, .. })
                    if Some(held.as_str()) == group.as_str()
            )
        })
        .map(|(service, _)| service.clone())
        .collect()
}

pub(in crate::plugin_manager) fn merge(value: &mut Value, patch: &Value) {
    match (value, patch) {
        (Value::Object(value), Value::Object(patch)) => {
            for (key, member) in patch {
                match value.get_mut(key) {
                    Some(existing) => merge(existing, member),
                    None => {
                        value.insert(key.clone(), member.clone());
                    }
                }
            }
        }
        (value, patch) => *value = patch.clone(),
    }
}

pub(in crate::plugin_manager) fn runtime_row_value(
    name: &str,
    dir: &Path,
    code: &record::Code,
) -> Option<Value> {
    match code.runtime {
        record::CodeRuntime::Binary => {
            let row = crate::plugin_manager::session_typescript::binary_plugin_row(name);
            let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
            Some(json!({
                "id": row,
                "name": crate::plugin_manager::session_typescript::binary_plugin_module(&row),
                "config": {
                    "entry": code.entry.to_str().expect("binary code.entry validated as UTF-8"),
                    "dir": dir.to_str().expect("binary plugin dir validated as UTF-8"),
                },
            }))
        }
        record::CodeRuntime::Node if code.isolated => {
            let iso = crate::plugin_manager::session_typescript::isolated_node_row(name);
            Some(json!({
                "id": iso,
                "name": crate::plugin_manager::session_typescript::isolated_node_module(&iso),
            }))
        }
        record::CodeRuntime::Node | record::CodeRuntime::Python => None,
    }
}

pub(in crate::plugin_manager) fn row_value(
    name: &str,
    id: &str,
    dir: &Path,
    manifest_name: &str,
    code: &record::Code,
    config: Value,
) -> Value {
    let mut row = json!({
        "id": row_id(name),
        "name": module(name, id, dir, manifest_name, code),
        "inject": code.inject,
        "config": config,
    });
    if !code.provides.is_empty() {
        row.as_object_mut()
            .expect("row value is an object")
            .insert("provides".to_owned(), Value::Object(code.provides.clone()));
    }
    row
}

pub(in crate::plugin_manager) fn names(
    record: &Record,
    defaults: &Defaults,
    builtins: &BTreeSet<String>,
) -> BTreeSet<String> {
    builtins
        .iter()
        .chain(defaults.plugins.keys())
        .chain(defaults.optional.keys())
        .chain(record.installed.iter().map(|entry| &entry.name))
        .chain(record.names.keys())
        .cloned()
        .collect()
}

pub(in crate::plugin_manager) fn shipped(
    defaults: &Defaults,
    builtins: &BTreeSet<String>,
    name: &str,
) -> Option<Use> {
    if builtins.contains(name) {
        Some(Use::Builtin)
    } else if defaults.plugins.contains_key(name) {
        Some(Use::Default)
    } else {
        None
    }
}

pub(in crate::plugin_manager) fn using(
    record: &Record,
    defaults: &Defaults,
    builtins: &BTreeSet<String>,
    name: &str,
) -> Option<Use> {
    if defaults.locked.iter().any(|locked| locked == name) {
        return shipped(defaults, builtins, name);
    }
    let choice = record.names.get(name).cloned().unwrap_or_default();
    if choice.off {
        return None;
    }
    match choice.use_.as_deref() {
        None => shipped(defaults, builtins, name),
        Some("builtin") => builtins.contains(name).then_some(Use::Builtin),
        Some("default") => {
            if defaults.plugins.contains_key(name) {
                Some(Use::Default)
            } else {
                builtins.contains(name).then_some(Use::Builtin)
            }
        }
        Some(id) => record
            .installed(id)
            .filter(|entry| entry.name == name)
            .map(|_| Use::Installed(id.to_owned())),
    }
}

pub(in crate::plugin_manager) fn dir_of(
    record: &Record,
    defaults: &Defaults,
    name: &str,
    used: &Use,
) -> Option<PathBuf> {
    match used {
        Use::Builtin => None,
        Use::Default => defaults.plugins.get(name).cloned(),
        Use::Installed(id) => record.installed(id).map(|entry| entry.dir.clone()),
    }
}

pub(in crate::plugin_manager) fn optional_source<'a>(
    record: &'a Record,
    used: &Use,
) -> Option<&'a str> {
    let Use::Installed(id) = used else {
        return None;
    };
    match record.installed(id).map(|entry| &entry.source) {
        Some(Source::Optional { optional }) => Some(optional),
        _ => None,
    }
}

pub(in crate::plugin_manager) fn manifest_used(
    record: &Record,
    used: &Use,
    dir: &Path,
) -> Result<Manifest, PluginError> {
    let manifest = Manifest::read(dir)?;
    match optional_source(record, used) {
        Some(_) => manifest.require_version(),
        None => Ok(manifest),
    }
}

#[derive(Default)]
pub(in crate::plugin_manager) struct Outcome {
    pub(in crate::plugin_manager) status: Option<Value>,
    pub(in crate::plugin_manager) skipped: Vec<Kind>,
    pub(in crate::plugin_manager) refused: Vec<Refusal>,
    pub(in crate::plugin_manager) restart_required: bool,
}
impl Outcome {
    pub(in crate::plugin_manager) fn into_map(self) -> Map<String, Value> {
        let mut map = self
            .status
            .and_then(|s| s.as_object().cloned())
            .unwrap_or_default();
        if !self.skipped.is_empty() {
            map.insert("skipped".into(), json!(self.skipped));
        }
        if !self.refused.is_empty() {
            map.insert("refused".into(), json!(refused_entries(&self.refused)));
        }
        if self.restart_required {
            map.insert("restartRequired".into(), json!(true));
        }
        map
    }
}

pub(in crate::plugin_manager) struct Change {
    pub(in crate::plugin_manager) before: Option<Use>,
    pub(in crate::plugin_manager) after: Option<Use>,
}

pub(in crate::plugin_manager) fn log_refused(plugin: &str, outcome: &Outcome) {
    for (kind, error, _) in &outcome.refused {
        let name = serde_json::to_value(kind).unwrap_or_default();
        tracing::warn!(
            %plugin,
            kind = name.as_str().unwrap_or_default(),
            %error,
            "plugin content refused",
        );
    }
}
