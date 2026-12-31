pub(crate) mod acquire;
pub mod hooks_settings;
mod management;
mod record;
pub mod runtime_manager;
pub mod session_typescript;
pub(crate) mod skills_management;
mod tools;

use crate::mcp::McpService;
use crate::methods::ManagementMethods;
use crate::plugin_manager::hooks_settings::HooksService;
use crate::settings::{Settings, SettingsScope};
use crate::ui::extensions::UiExtensions;
use acquire::PluginsDir;
use dim_agent_capabilities::methods::{Interruption, MethodCall, MethodDecl, Progress, RpcError};
use dim_agent_capabilities::skills::{PluginRoot, SkillIssue, SkillRoot, SkillsCatalog};
use dim_agent_runtime::{Names, PartRegistry, PartScope};
pub use record::Defaults;
use record::{Choice, Installed, Kind, Manifest, Record, Source};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_loader::report::{EntryInfo, EntryStatus};
use rutis_loader::{Loader, LoaderError, Patch, ServiceCatalog};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

mod owners;
mod plugin;
mod state;
#[cfg(all(test, unix))]
mod tests;
mod types;
pub(crate) use owners::Owners;
pub(in crate::plugin_manager) use owners::*;
pub(crate) use plugin::PluginManagerPlugin;
pub(crate) use state::State;
pub(in crate::plugin_manager) use state::*;
pub(in crate::plugin_manager) use types::*;
pub use types::{LAYER, PluginError};

#[derive(Clone)]
pub(crate) struct Manager {
    state: Arc<State>,
    loader: Arc<Loader>,
    ctx: Ctx,
    runtimes: Key<crate::plugin_manager::runtime_manager::RuntimeService>,
    owners: Owners,
    settings: Key<Settings>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallParams {
    source: SourceParams,
    id: Option<String>,
    enable: Option<bool>,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    replace: Option<String>,
}
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum SourceParams {
    Path {
        path: PathBuf,
    },
    Git {
        git: String,
        #[serde(rename = "ref")]
        reference: Option<String>,
    },
    Optional {
        optional: String,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameParams {
    name: String,
    #[serde(rename = "use")]
    use_: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdParams {
    id: String,
    #[serde(rename = "ref")]
    reference: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

fn decode<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, PluginError> {
    serde_json::from_value(params)
        .map_err(|error| PluginError::new("invalid_params", error.to_string()))
}

pub(crate) const METHODS: [&str; 7] = [
    "plugin.list",
    "plugin.install",
    "plugin.enable",
    "plugin.disable",
    "plugin.reload",
    "plugin.update",
    "plugin.remove",
];

impl Manager {
    fn builtins(&self) -> &BTreeSet<String> {
        self.state
            .builtins
            .get()
            .expect("built-in rows are set before the loader starts")
    }

    fn locked(&self, name: &str) -> bool {
        self.state
            .defaults
            .locked
            .iter()
            .any(|locked| locked == name)
    }

    fn using(&self, record: &Record, name: &str) -> Option<Use> {
        using(record, &self.state.defaults, self.builtins(), name)
    }

    fn shipped(&self, name: &str) -> Option<Use> {
        shipped(&self.state.defaults, self.builtins(), name)
    }

    fn commit<T>(
        &self,
        name: impl Fn(&Record, &T) -> String,
        change: impl FnOnce(&mut Record) -> Result<T, PluginError>,
    ) -> Result<(T, Change), PluginError> {
        let mut record = self.state.record.lock().unwrap();
        let mut next = record.clone();
        let value = change(&mut next)?;
        let name = name(&next, &value);
        let change = Change {
            before: self.using(&record, &name),
            after: self.using(&next, &name),
        };
        next.write(&self.state.record_path).map_err(|error| {
            PluginError::new("acquire_failed", format!("plugins.json: {error}"))
        })?;
        *record = next;
        Ok((value, change))
    }

    pub async fn call(
        &self,
        method: &str,
        params: Value,
        progress: Option<&Progress>,
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let phase = |phase: &str| {
            if let Some(progress) = progress {
                progress.send(json!({"phase": phase}));
            }
        };
        match method {
            "plugin.list" => {
                let Empty {} = decode(params)?;
                Ok(self.list().await)
            }
            "plugin.install" => self.install(decode(params)?, &phase, cancel).await,
            "plugin.enable" => self.enable(decode(params)?).await,
            "plugin.disable" => {
                let NameParams { name, use_: None } = decode(params)? else {
                    return Err(PluginError::new("invalid_params", "disable takes no use"));
                };
                self.disable(&name).await
            }
            "plugin.reload" => {
                let NameParams { name, use_: None } = decode(params)? else {
                    return Err(PluginError::new("invalid_params", "reload takes no use"));
                };
                self.reload(&name).await
            }
            "plugin.update" => self.update(decode(params)?, &phase, cancel).await,
            "plugin.remove" => {
                let IdParams {
                    id,
                    reference: None,
                } = decode(params)?
                else {
                    return Err(PluginError::new("invalid_params", "remove takes no ref"));
                };
                self.remove(&id).await
            }
            _ => Err(PluginError::new("unknown_method", method.to_owned())),
        }
    }

    async fn install(
        &self,
        params: InstallParams,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let enable = params.enable.unwrap_or(true);
        let overwrite = params.overwrite;
        if let Some(slot) = &params.replace {
            if matches!(params.source, SourceParams::Optional { .. }) {
                return Err(PluginError::new(
                    "invalid_params",
                    "optional plugins cannot use replace",
                ));
            }
            if self.locked(slot) {
                return Err(PluginError::new(
                    "plugin_locked",
                    format!("{slot} is locked"),
                ));
            }
            if self.shipped(slot).is_none() {
                return Err(PluginError::new(
                    "slot_not_found",
                    format!("no replaceable slot {slot:?}"),
                ));
            }
        }
        if let Some(id) = &params.id {
            acquire::check_id(id)?;
            if !overwrite {
                self.refuse_installed(id)?;
            }
        }
        let _fs = self.state.fs.lock().await;
        phase("fetch");
        let mut placed: Option<PathBuf> = None;
        let result = async {
            let (id, manifest, source, dir) = match params.source {
                SourceParams::Path { path } => {
                    let dir = std::fs::canonicalize(&path).map_err(|error| {
                        PluginError::new("invalid_source", format!("{}: {error}", path.display()))
                    })?;
                    phase("check");
                    let manifest = Manifest::read(&dir)?;
                    let id = self.resolve_id(
                        params.id.as_deref(),
                        params.replace.as_deref(),
                        &manifest,
                        Some(&dir),
                        overwrite,
                    )?;
                    (id, manifest, Source::Path { path: dir.clone() }, dir)
                }
                SourceParams::Git { git, reference } => {
                    acquire::check_git_url(&git)?;
                    let staging = self.state.dirs.stage()?;
                    let commit = acquire::clone(&git, reference.as_deref(), &staging).await?;
                    phase("check");
                    let manifest = acquire::manifest_of(&staging)?;
                    let id = self.resolve_id(
                        params.id.as_deref(),
                        params.replace.as_deref(),
                        &manifest,
                        None,
                        overwrite,
                    )?;
                    self.dependencies(&manifest, &staging, phase, cancel)
                        .await?;
                    let target = self.state.dirs.acquisition_dir(&id, &commit)?;
                    let dir = staging.place(&self.state.dirs, &target)?;
                    placed = Some(dir.clone());
                    let manifest = Manifest::read(&dir)?;
                    let source = Source::Git {
                        git,
                        reference,
                        commit,
                    };
                    (id, manifest, source, dir)
                }
                SourceParams::Optional { optional } => {
                    let shipped = self.shipped_optional(&optional)?;
                    let staging = self.state.dirs.stage()?;
                    acquire::copy(shipped, &acquire::work_dir(&staging))?;
                    phase("check");
                    let manifest = acquire::manifest_of(&staging)?.require_version()?;
                    if manifest.name != optional {
                        return Err(PluginError::new(
                            "name_changed",
                            format!(
                                "the shipped optional plugin {optional:?} names {:?}",
                                manifest.name
                            ),
                        ));
                    }
                    let id =
                        self.resolve_id(params.id.as_deref(), None, &manifest, None, overwrite)?;
                    self.dependencies(&manifest, &staging, phase, cancel)
                        .await?;
                    let version = manifest
                        .version
                        .clone()
                        .expect("an optional plugin's manifest names its version");
                    let target = self.state.dirs.acquisition_dir(&id, &version)?;
                    let dir = staging.place(&self.state.dirs, &target)?;
                    placed = Some(dir.clone());
                    let manifest = Manifest::read(&dir)?;
                    (id, manifest, Source::Optional { optional }, dir)
                }
            };
            let target_name = params
                .replace
                .clone()
                .unwrap_or_else(|| manifest.name.clone());
            let version = match &source {
                Source::Optional { .. } => manifest.version.clone(),
                _ => None,
            };
            let entry = Installed {
                id: id.clone(),
                name: target_name.clone(),
                source,
                dir,
                kinds: manifest.kinds(),
                version,
            };
            let locked = self.locked(&target_name);
            Ok::<_, PluginError>((id, entry, locked))
        }
        .await;
        let (id, entry, locked) = match result {
            Ok(done) => done,
            Err(error) => {
                cleanup_placed(&self.state.dirs, placed);
                return Err(error);
            }
        };
        let _applying = self.state.applying.lock().await;
        let name = entry.name.clone();
        let turn_on = enable && !locked;
        let replacing_active = if overwrite {
            let record = self.state.record.lock().unwrap();
            record.installed(&id).is_some_and(|existing| {
                self.using(&record, &existing.name) == Some(Use::Installed(id.clone()))
            })
        } else {
            false
        };
        let entry_dir = entry.dir.clone();
        let entry_has_code = entry.kinds.contains(&record::Kind::Code);
        let (replaced_same_dir, replaced, change) = match self.commit(
            |_, _| name.clone(),
            |record| {
                let mut replaced_existing = false;
                let mut previous_dir = None;
                if let Some(position) = record.installed.iter().position(|item| item.id == id) {
                    if !overwrite {
                        return Err(PluginError::new(
                            "plugin_exists",
                            format!("{id} is installed"),
                        ));
                    }
                    let previous = record.installed.remove(position);
                    previous_dir = Some(previous.dir);
                    replaced_existing = true;
                    if previous.name != name
                        && let Some(choice) = record.names.get_mut(&previous.name)
                        && choice.use_.as_deref() == Some(id.as_str())
                    {
                        choice.use_ = None;
                        if self.shipped(&previous.name).is_none() || *choice == Choice::default() {
                            record.names.remove(&previous.name);
                        }
                    }
                }
                record.installed.push(entry);
                if turn_on {
                    record.names.insert(
                        name.clone(),
                        Choice {
                            use_: Some(id.clone()),
                            off: false,
                        },
                    );
                }
                Ok((
                    previous_dir.as_deref() == Some(entry_dir.as_path()),
                    replaced_existing,
                ))
            },
        ) {
            Ok(((same_dir, replaced_existing), change)) => (same_dir, replaced_existing, change),
            Err(error) => {
                cleanup_placed(&self.state.dirs, placed);
                return Err(error);
            }
        };
        if replaced {
            self.state.dirs.remove_python_link(&python_package(&id));
            self.state.update_errors.lock().unwrap().remove(&id);
        }
        let mut withdraw_refusals = Vec::new();
        if replacing_active && let Err(failed) = self.owners.withdraw(&id, &CONTENT).await {
            for (kind, error) in failed {
                withdraw_refusals.push(owners::refused(kind, error));
            }
        }
        phase("load");
        let enabled = change.after == Some(Use::Installed(id.clone()));
        let same_active = replaced_same_dir && change.before == change.after && enabled;
        let mut outcome = self.switch_locked(&name, change, true).await;
        if !enabled {
            for refusal in withdraw_refusals {
                if !outcome
                    .refused
                    .iter()
                    .any(|existing| existing.0 == refusal.0)
                {
                    outcome.refused.push(refusal);
                }
            }
        }
        if same_active
            && entry_has_code
            && let Ok(manifest) = Manifest::read(&entry_dir)
            && let Some(code) = &manifest.code
            && missing_instance_names(self.state.catalog.get().expect("set at startup"), code)
                .is_empty()
        {
            let row = dedicated_runtime_row(&name, code).unwrap_or_else(|| row_id(&name));
            if let Err(error) = self.loader.reload(&row).await {
                tracing::warn!(%row, %error, "plugin overwrite reload refused");
            }
        }
        let mut reply = outcome.into_map();
        reply.insert("id".into(), json!(id));
        reply.insert("name".into(), json!(name));
        reply.insert("enabled".into(), json!(enabled));
        if locked {
            reply.insert("locked".into(), json!(true));
        }
        Ok(Value::Object(reply))
    }

    fn refuse_installed(&self, id: &str) -> Result<(), PluginError> {
        if self.state.record.lock().unwrap().installed(id).is_some() {
            return Err(PluginError::new(
                "plugin_exists",
                format!("{id} is installed"),
            ));
        }
        Ok(())
    }

    fn resolve_id(
        &self,
        given: Option<&str>,
        replace: Option<&str>,
        manifest: &Manifest,
        local_dir: Option<&Path>,
        overwrite: bool,
    ) -> Result<String, PluginError> {
        if let Some(id) = given {
            return Ok(id.to_owned());
        }
        let id = if let Some(slot) = replace {
            let from_manifest = (manifest.name != slot)
                .then(|| manifest.name.to_lowercase())
                .filter(|candidate| acquire::check_id(candidate).is_ok());
            let from_dir = local_dir
                .and_then(|dir| dir.file_name())
                .and_then(|name| name.to_str())
                .map(str::to_lowercase)
                .filter(|candidate| acquire::check_id(candidate).is_ok());
            match from_manifest.or(from_dir) {
                Some(candidate) => candidate,
                None => {
                    let fallback = manifest.name.to_lowercase();
                    acquire::check_id(&fallback)?;
                    fallback
                }
            }
        } else {
            let id = manifest.name.to_lowercase();
            acquire::check_id(&id)?;
            id
        };
        if !overwrite {
            self.refuse_installed(&id)?;
        }
        Ok(id)
    }

    fn shipped_optional(&self, name: &str) -> Result<&Path, PluginError> {
        self.state
            .defaults
            .optional
            .get(name)
            .map(PathBuf::as_path)
            .ok_or_else(|| {
                PluginError::new(
                    "optional_not_found",
                    format!("the default configuration file ships no optional plugin {name:?}"),
                )
            })
    }

    async fn dependencies(
        &self,
        manifest: &Manifest,
        staging: &acquire::Staging,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), PluginError> {
        if manifest.dependencies.is_none() {
            return Ok(());
        }
        phase("dependencies");
        let Some(runtimes) = self.ctx.get_at(&self.runtimes) else {
            return Err(PluginError::new(
                "node_unavailable",
                "RuntimeManager is not part of this host",
            ));
        };
        let work = std::fs::canonicalize(acquire::work_dir(staging))
            .map_err(|error| PluginError::new("acquire_failed", error.to_string()))?;
        runtimes
            .install_packages(&work, cancel)
            .await
            .map_err(packages_error)
    }

    fn known(&self, record: &Record, name: &str) -> bool {
        self.shipped(name).is_some() || record.installed.iter().any(|entry| entry.name == name)
    }

    fn not_found(&self, name: &str) -> PluginError {
        if self.state.defaults.optional.contains_key(name) {
            return PluginError::new(
                "plugin_not_found",
                format!(
                    "no plugin {name:?}; install it with plugin.install {{source: {{optional: {name:?}}}}}"
                ),
            );
        }
        not_found(name)
    }

    async fn enable(&self, params: NameParams) -> Result<Value, PluginError> {
        let NameParams { name, use_ } = params;
        if self.locked(&name) {
            let current = self.shipped(&name).map(|used| used.wire().to_owned());
            if use_.is_some() && use_ != current {
                return Err(PluginError::new(
                    "plugin_locked",
                    format!("{name} is locked"),
                ));
            }
            return Ok(Value::Object(
                self.status_of(&name, self.shipped(&name).as_ref())
                    .into_map(),
            ));
        }
        let _applying = self.state.applying.lock().await;
        let ((), change) = self.commit(
            |_, ()| name.clone(),
            |record| {
                if !self.known(record, &name) {
                    return Err(self.not_found(&name));
                }
                let choice = record.names.entry(name.clone()).or_default();
                if let Some(use_) = &use_ {
                    choice.use_ = Some(use_.clone());
                }
                choice.off = false;
                let choice = choice.clone();
                if self.using(record, &name).is_none() {
                    return Err(match &choice.use_ {
                        Some(use_) => not_found(use_),
                        None => PluginError::new(
                            "plugin_not_found",
                            format!("{name} has no plugin to use: give one with use"),
                        ),
                    });
                }
                if choice == Choice::default() {
                    record.names.remove(&name);
                }
                Ok(())
            },
        )?;
        Ok(Value::Object(
            self.switch_locked(&name, change, true).await.into_map(),
        ))
    }

    fn withdraw_targets(&self, record: &Record, name: &str) -> Vec<String> {
        let mut active_elsewhere = BTreeSet::new();
        for other in names(record, &self.state.defaults, self.builtins()) {
            if other == name {
                continue;
            }
            if let Some(used) = self.using(record, &other)
                && let Some(plugin) = own_id(&other, &used)
            {
                active_elsewhere.insert(plugin.to_owned());
            }
        }
        let mut targets = BTreeSet::new();
        if let Some(used) = self.using(record, name)
            && let Some(plugin) = own_id(name, &used)
        {
            targets.insert(plugin.to_owned());
        }
        if self.state.defaults.plugins.contains_key(name) && !active_elsewhere.contains(name) {
            targets.insert(name.to_owned());
        }
        for entry in record.installed.iter().filter(|entry| entry.name == name) {
            if !active_elsewhere.contains(&entry.id) {
                targets.insert(entry.id.clone());
            }
        }
        targets.into_iter().collect()
    }

    async fn disable(&self, name: &str) -> Result<Value, PluginError> {
        if self.locked(name) {
            return Err(PluginError::new(
                "plugin_locked",
                format!("{name} is locked"),
            ));
        }
        let _applying = self.state.applying.lock().await;
        let targets = {
            let record = self.state.record.lock().unwrap();
            if !self.known(&record, name) {
                return Err(self.not_found(name));
            }
            self.withdraw_targets(&record, name)
        };
        let mut errors = Vec::new();
        for plugin in &targets {
            if let Err(failed) = self.owners.withdraw(plugin, &CONTENT).await {
                errors.extend(failed);
            }
        }
        if !errors.is_empty() {
            return Err(withdraw_error(&errors));
        }
        let ((), _) = self.commit(
            |_, ()| name.to_owned(),
            |record| {
                record.names.entry(name.to_owned()).or_default().off = true;
                Ok(())
            },
        )?;
        self.apply_locked().await;
        Ok(json!({}))
    }

    async fn remove(&self, id: &str) -> Result<Value, PluginError> {
        if id == "builtin" || id == "default" {
            return Err(PluginError::new(
                "not_removable",
                "built-in and default plugins can be turned off, not removed",
            ));
        }
        let _fs = self.state.fs.lock().await;
        let _applying = self.state.applying.lock().await;
        let active = {
            let record = self.state.record.lock().unwrap();
            let entry = record.installed(id).ok_or_else(|| not_found(id))?;
            self.using(&record, &entry.name) == Some(Use::Installed(id.to_owned()))
        };
        if active && let Err(failed) = self.owners.withdraw(id, &CONTENT).await {
            return Err(withdraw_error(&failed));
        }
        let (entry, change) = self.commit(
            |_, entry: &Installed| entry.name.clone(),
            |record| {
                let index = record
                    .installed
                    .iter()
                    .position(|entry| entry.id == id)
                    .ok_or_else(|| not_found(id))?;
                let entry = record.installed.remove(index);
                if let Some(choice) = record.names.get_mut(&entry.name)
                    && choice.use_.as_deref() == Some(id)
                {
                    choice.use_ = None;
                    if self.shipped(&entry.name).is_none() || *choice == Choice::default() {
                        record.names.remove(&entry.name);
                    }
                }
                Ok(entry)
            },
        )?;
        self.switch_locked(&entry.name, change, false).await;
        self.state
            .dirs
            .remove_python_link(&python_package(&entry.id));
        self.state.update_errors.lock().unwrap().remove(&entry.id);
        Ok(json!({}))
    }

    async fn reload(&self, name: &str) -> Result<Value, PluginError> {
        let _applying = self.state.applying.lock().await;
        let used = {
            let record = self.state.record.lock().unwrap();
            if !self.known(&record, name) {
                return Err(self.not_found(name));
            }
            self.using(&record, name)
        };
        let dir = match &used {
            None => {
                return Err(PluginError::new(
                    "plugin_not_found",
                    format!("{name} is off"),
                ));
            }
            Some(Use::Builtin) => {
                return Err(PluginError::new(
                    "not_reloadable",
                    format!("{name} is built in: it needs a rebuild; replace it instead"),
                ));
            }
            Some(used) => {
                let record = self.state.record.lock().unwrap();
                dir_of(&record, &self.state.defaults, name, used)
                    .expect("a used plugin has a directory")
            }
        };
        let manifest = match Manifest::read(&dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                let plugin = own_id(name, used.as_ref().expect("in use")).expect("not built in");
                let _ = self.owners.withdraw(plugin, &[Kind::Ui]).await;
                return Err(error);
            }
        };
        let slot_alias = matches!(&used, Some(Use::Installed(_))) && self.shipped(name).is_some();
        if manifest.name != name && !slot_alias {
            let plugin = own_id(name, used.as_ref().expect("in use")).expect("not built in");
            let _ = self.owners.withdraw(plugin, &[Kind::Ui]).await;
            return Err(PluginError::new(
                "name_changed",
                format!(
                    "the manifest now names {:?}; install it again",
                    manifest.name
                ),
            ));
        }
        if let Some(Use::Installed(id)) = &used {
            let kinds = manifest.kinds();
            let id = id.clone();
            self.commit(
                |_, ()| name.to_owned(),
                |record| {
                    if let Some(entry) = record.installed.iter_mut().find(|entry| entry.id == id) {
                        entry.kinds = kinds;
                    }
                    Ok(())
                },
            )?;
        }
        let mut outcome = Outcome::default();
        let plugin = own_id(name, used.as_ref().expect("in use")).expect("not a built-in");
        self.owners
            .register(plugin, &dir, &manifest, &CONTENT, &mut outcome)
            .await;
        let row = row_id(name);
        match &manifest.code {
            None => self.apply_locked().await,
            Some(code)
                if !missing_instance_names(
                    self.state.catalog.get().expect("set at startup"),
                    code,
                )
                .is_empty() =>
            {
                outcome.restart_required = true;
            }
            Some(code) => {
                let current = self.loader.get(&row);
                let module = module(
                    name,
                    own_id(name, used.as_ref().expect("in use")).expect("not a built-in"),
                    &dir,
                    &manifest.name,
                    code,
                );
                let expected_runtime_row = runtime_row_value(name, &dir, code);
                let runtime_same = match &expected_runtime_row {
                    Some(expected) => self
                        .loader
                        .get(expected["id"].as_str().expect("runtime row id"))
                        .is_some_and(|entry| {
                            entry.options["name"] == expected["name"]
                                && entry.options.get("config") == expected.get("config")
                        }),
                    None => true,
                };
                let same = runtime_same
                    && current.as_ref().is_some_and(|entry| {
                        entry.options["name"] == json!(module)
                            && entry.options.get("inject").cloned().unwrap_or(json!([]))
                                == json!(code.inject)
                            && entry.options.get("provides").cloned().unwrap_or(json!({}))
                                == Value::Object(code.provides.clone())
                            && entry.options.get("config")
                                == Some(&self.state.config_of(name, &code.config))
                    });
                if same {
                    if let Some(runtime_row) = dedicated_runtime_row(name, code) {
                        if let Err(error) = self.loader.reload(&runtime_row).await {
                            tracing::warn!(
                                %runtime_row,
                                %error,
                                "dedicated plugin runtime reload refused"
                            );
                        }
                    } else if let Err(error) = self.loader.reload(&row).await {
                        tracing::warn!(%row, %error, "plugin reload refused");
                    }
                } else {
                    self.apply_locked().await;
                }
            }
        }
        if let Some(code) = &manifest.code {
            outcome.status = Some(self.code_status(name, code));
        }
        Ok(Value::Object(outcome.into_map()))
    }

    async fn update(
        &self,
        params: IdParams,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let IdParams { id, reference } = params;
        let entry = self
            .state
            .record
            .lock()
            .unwrap()
            .installed(&id)
            .cloned()
            .ok_or_else(|| not_found(&id))?;
        let _fs = self.state.fs.lock().await;
        match entry.source.clone() {
            Source::Path { .. } => Err(PluginError::new(
                "not_updatable",
                format!("{id} is a local directory: reload it"),
            )),
            Source::Git { .. } => self.update_git(entry, reference, phase, cancel).await,
            Source::Optional { optional } => {
                self.update_optional(entry, optional, phase, cancel).await
            }
        }
    }

    async fn update_git(
        &self,
        entry: Installed,
        reference: Option<String>,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let id = entry.id.clone();
        let Source::Git {
            git,
            reference: recorded,
            commit: old,
        } = &entry.source
        else {
            unreachable!("a Git source");
        };
        let reference = reference.or_else(|| recorded.clone());
        phase("fetch");
        let staging = self.state.dirs.stage()?;
        let commit = acquire::clone(git, reference.as_deref(), &staging).await?;
        if &commit == old {
            if &reference != recorded {
                let _applying = self.state.applying.lock().await;
                self.commit(
                    |_, ()| entry.name.clone(),
                    |record| {
                        if let Some(Installed {
                            source:
                                Source::Git {
                                    reference: stored, ..
                                },
                            ..
                        }) = record.installed.iter_mut().find(|current| current.id == id)
                        {
                            stored.clone_from(&reference);
                        }
                        Ok(())
                    },
                )?;
            }
            return Ok(json!({"commit": commit}));
        }
        phase("check");
        let manifest = acquire::manifest_of(&staging)?;
        if manifest.name != entry.name && !self.is_slot_alias(&entry, &manifest) {
            return Err(PluginError::new(
                "name_changed",
                format!("the new commit names {:?}; install it again", manifest.name),
            ));
        }
        self.dependencies(&manifest, &staging, phase, cancel)
            .await?;
        let target = self.state.dirs.acquisition_dir(&id, &commit)?;
        let dir = staging.place(&self.state.dirs, &target)?;
        let manifest = match Manifest::read(&dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                let _ = self.state.dirs.delete(&dir);
                return Err(error);
            }
        };
        let _applying = self.state.applying.lock().await;
        let committed = self.commit(
            |_, ()| entry.name.clone(),
            |record| {
                let current = record
                    .installed
                    .iter_mut()
                    .find(|current| current.id == id)
                    .ok_or_else(|| not_found(&id))?;
                current.source = Source::Git {
                    git: git.clone(),
                    reference: reference.clone(),
                    commit: commit.clone(),
                };
                current.dir = dir.clone();
                current.kinds = manifest.kinds();
                Ok(())
            },
        );
        let ((), change) = match committed {
            Ok(done) => done,
            Err(error) => {
                let _ = self.state.dirs.delete(&dir);
                return Err(error);
            }
        };
        phase("load");
        let mut reply = Map::new();
        if change.after == Some(Use::Installed(id.clone())) {
            reply = self
                .switch_locked(&entry.name, change, true)
                .await
                .into_map();
        }
        reply.insert("commit".into(), json!(commit));
        Ok(Value::Object(reply))
    }

    fn is_slot_alias(&self, entry: &Installed, manifest: &Manifest) -> bool {
        self.shipped(&entry.name).is_some()
            && Manifest::read(&entry.dir).is_ok_and(|previous| previous.name == manifest.name)
    }

    async fn update_optional(
        &self,
        entry: Installed,
        optional: String,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let id = entry.id.clone();
        let result = self
            .update_optional_copy(entry, optional, phase, cancel)
            .await;
        let mut errors = self.state.update_errors.lock().unwrap();
        match &result {
            Ok(_) => {
                errors.remove(&id);
            }
            Err(_) if cancel.is_cancelled() => {}
            Err(error) => {
                errors.insert(id, error.clone());
            }
        }
        result
    }

    async fn update_optional_copy(
        &self,
        entry: Installed,
        optional: String,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let id = entry.id.clone();
        let shipped = self.shipped_optional(&optional)?;
        phase("fetch");
        let staging = self.state.dirs.stage()?;
        acquire::copy(shipped, &acquire::work_dir(&staging))?;
        phase("check");
        let manifest = acquire::manifest_of(&staging)?.require_version()?;
        if manifest.name != entry.name && !self.is_slot_alias(&entry, &manifest) {
            return Err(PluginError::new(
                "name_changed",
                format!(
                    "the shipped plugin names {:?}; install it again",
                    manifest.name
                ),
            ));
        }
        self.dependencies(&manifest, &staging, phase, cancel)
            .await?;
        let version = manifest
            .version
            .clone()
            .expect("an optional plugin's manifest names its version");
        let target = self.state.dirs.acquisition_dir(&id, &version)?;
        let dir = staging.place(&self.state.dirs, &target)?;
        let manifest = match Manifest::read(&dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                let _ = self.state.dirs.delete(&dir);
                return Err(error);
            }
        };
        let _applying = self.state.applying.lock().await;
        let committed = self.commit(
            |_, ()| entry.name.clone(),
            |record| {
                let current = record
                    .installed
                    .iter_mut()
                    .find(|current| current.id == id)
                    .ok_or_else(|| not_found(&id))?;
                current.source = Source::Optional {
                    optional: optional.clone(),
                };
                current.dir = dir.clone();
                current.kinds = manifest.kinds();
                current.version = Some(version.clone());
                Ok(())
            },
        );
        let ((), change) = match committed {
            Ok(done) => done,
            Err(error) => {
                let _ = self.state.dirs.delete(&dir);
                return Err(error);
            }
        };
        phase("load");
        let mut reply = Map::new();
        if change.after == Some(Use::Installed(id.clone())) {
            reply = self
                .switch_locked(&entry.name, change, true)
                .await
                .into_map();
        }
        reply.insert("version".into(), json!(version));
        Ok(Value::Object(reply))
    }

    async fn reacquire_optional(&self, cancel: &CancellationToken) {
        tokio::select! {
            () = self.state.after_content_start() => {}
            () = cancel.cancelled() => return,
        }
        let installed: Vec<Installed> = self.state.record.lock().unwrap().installed.clone();
        for entry in installed {
            if cancel.is_cancelled() {
                return;
            }
            let Source::Optional { optional } = &entry.source else {
                continue;
            };
            let Some(shipped) = self.state.defaults.optional.get(optional).cloned() else {
                continue;
            };
            if !self.optional_version_differs(&entry, &shipped) {
                continue;
            }
            let _fs = self.state.fs.lock().await;
            if cancel.is_cancelled() {
                return;
            }
            let current = self
                .state
                .record
                .lock()
                .unwrap()
                .installed(&entry.id)
                .cloned();
            let Some(current) = current else {
                continue;
            };
            let Source::Optional { optional } = current.source.clone() else {
                continue;
            };
            let Some(shipped) = self.state.defaults.optional.get(&optional).cloned() else {
                continue;
            };
            if !self.optional_version_differs(&current, &shipped) {
                continue;
            }
            if let Err(error) = self
                .update_optional(current, optional, &(|_: &str| {}), cancel)
                .await
            {
                tracing::warn!(plugin = %entry.id, %error, "optional plugin re-acquisition failed");
            }
        }
    }

    fn optional_version_differs(&self, entry: &Installed, shipped: &Path) -> bool {
        let shipped = match std::fs::canonicalize(shipped) {
            Ok(dir) => dir,
            Err(error) => {
                tracing::warn!(
                    plugin = %entry.id,
                    path = %shipped.display(),
                    %error,
                    "optional plugin re-acquisition skipped: the shipped directory cannot be read"
                );
                return false;
            }
        };
        let manifest = match Manifest::read(&shipped) {
            Ok(manifest) => manifest,
            Err(error) => {
                tracing::warn!(
                    plugin = %entry.id,
                    path = %shipped.display(),
                    %error,
                    "optional plugin re-acquisition skipped: the shipped manifest cannot be read"
                );
                return false;
            }
        };
        match manifest.version {
            Some(version) => Some(&version) != entry.version.as_ref(),
            None => {
                tracing::warn!(
                    plugin = %entry.id,
                    path = %shipped.display(),
                    "optional plugin re-acquisition skipped: the shipped manifest names no version"
                );
                false
            }
        }
    }

    async fn apply_locked(&self) {
        let record = self.state.record.lock().unwrap().clone();
        let (patches, _, unreadable) = self.state.derive(&record);
        let mut layers = self.loader.layers();
        match layers.iter_mut().find(|layer| layer.name == LAYER) {
            Some(layer) => layer.patches = patches,
            None => layers.push(rutis_loader::Layer::new(LAYER, patches)),
        }
        if let Err(error) = self.loader.reconcile(layers, None).await {
            tracing::warn!(%error, "plugin layer reconcile refused");
        }
        for plugin in unreadable {
            let _ = self.owners.withdraw(&plugin, &CONTENT).await;
        }
    }

    async fn switch_locked(&self, name: &str, change: Change, request_runtime: bool) -> Outcome {
        self.apply_locked().await;
        let before = change.before.as_ref().and_then(|used| own_id(name, used));
        let after = change.after.as_ref().and_then(|used| own_id(name, used));
        if let Some(before) = before
            && Some(before) != after
        {
            let _ = self.owners.withdraw(before, &CONTENT).await;
        }
        if change.after.is_some()
            && let Some((_, kind)) = OWNERS.iter().find(|(owner, _)| *owner == name)
        {
            self.state.reconcile_content(&self.owners, &[*kind]).await;
        }
        let used = change.after.as_ref();
        let Some(used @ (Use::Default | Use::Installed(_))) = used else {
            return self.status_of(name, used);
        };
        let dir = {
            let record = self.state.record.lock().unwrap();
            dir_of(&record, &self.state.defaults, name, used)
        };
        let manifest = match dir.as_deref().map(Manifest::read) {
            Some(Ok(manifest)) => manifest,
            Some(Err(error)) => {
                return Outcome {
                    status: Some(json!({"status": "failed", "error": error.to_string()})),
                    ..Default::default()
                };
            }
            None => return Outcome::default(),
        };
        let mut outcome = Outcome::default();
        let plugin = own_id(name, used).expect("not a built-in");
        let dir = dir.expect("a used plugin has a directory");
        self.owners
            .register(plugin, &dir, &manifest, &CONTENT, &mut outcome)
            .await;
        if let Some(code) = &manifest.code {
            if request_runtime && let Some(runtimes) = self.ctx.get_at(&self.runtimes) {
                let runtime = match code.runtime {
                    record::CodeRuntime::Python => {
                        Some(crate::plugin_manager::runtime_manager::Kind::Python)
                    }
                    record::CodeRuntime::Node => {
                        Some(crate::plugin_manager::runtime_manager::Kind::Node)
                    }
                    record::CodeRuntime::Binary => None,
                };
                if let Some(runtime) = runtime
                    && let Err(error) = runtimes.install(runtime)
                {
                    tracing::warn!(%error, "the runtime configuration did not read");
                }
            }
            if missing_instance_names(self.state.catalog.get().expect("set at startup"), code)
                .is_empty()
            {
                outcome.status = Some(self.code_status(name, code));
            } else {
                outcome.restart_required = true;
            }
        }
        outcome
    }

    fn status_of(&self, name: &str, used: Option<&Use>) -> Outcome {
        let row = match used {
            Some(Use::Builtin) => name.to_owned(),
            Some(_) => row_id(name),
            None => return Outcome::default(),
        };
        Outcome {
            status: Some(self.status(&row)),
            ..Default::default()
        }
    }

    fn status(&self, row: &str) -> Value {
        let Some(entry) = self.loader.get(row) else {
            return json!({"status": "failed", "error": "the row is not loaded"});
        };
        status_value(&self.loader, &entry)
    }

    fn code_status(&self, name: &str, code: &record::Code) -> Value {
        let row = row_id(name);
        let status = self.status(&row);
        let Some(runtime_row) = dedicated_runtime_row(name, code) else {
            return status;
        };
        if status["status"] == "running" {
            return status;
        }
        if let Some(runtime) = self
            .ctx
            .get_at(&crate::plugin_manager::session_typescript::RuntimeStatus::key(&runtime_row))
            && let crate::plugin_manager::session_typescript::RuntimeState::Down(why) =
                runtime.state()
        {
            return json!({"status": "failed", "error": why});
        }
        if let Some(runtime_entry) = self.loader.get(&runtime_row)
            && !matches!(
                runtime_entry.status,
                EntryStatus::Running(rutis::host::Snapshot {
                    state: rutis::host::FiberState::Active,
                    ..
                })
            )
        {
            return status_value(&self.loader, &runtime_entry);
        }
        status
    }

    pub(crate) fn sources(
        &self,
        name: &str,
    ) -> Result<(Option<Arc<Settings>>, Vec<crate::settings::DeclaredSource>), PluginError> {
        let record = self.state.record.lock().unwrap().clone();
        if !names(&record, &self.state.defaults, self.builtins()).contains(name) {
            return Err(not_found(name));
        }
        let row = match self.using(&record, name) {
            None => return Ok((None, Vec::new())),
            Some(Use::Builtin) => name.to_owned(),
            Some(_) => row_id(name),
        };
        let Some(settings) = self.ctx.get_at(&self.settings) else {
            return Ok((None, Vec::new()));
        };
        let sources = self
            .loader
            .get(&row)
            .and_then(|entry| entry.view)
            .map(|view| {
                settings.declared_sources(crate::settings::DeclaredSources {
                    instance: Some(view.instance().to_string()),
                })
            })
            .unwrap_or_default();
        Ok((Some(settings), sources))
    }

    fn provided_services(&self) -> BTreeMap<String, BTreeSet<String>> {
        let Some(catalog) = self.state.catalog.get() else {
            return BTreeMap::new();
        };
        let diagnostics = self.ctx.diagnostics();
        let plugins: BTreeMap<_, _> = diagnostics
            .plugins
            .iter()
            .map(|plugin| (plugin.id, plugin))
            .collect();
        let owner_slot = |mut id: rutis::host::PluginId| -> Option<&str> {
            let mut seen = BTreeSet::new();
            while seen.insert(id) {
                let plugin = plugins.get(&id)?;
                if let Some(row) = plugin.row.as_deref() {
                    return Some(row.strip_prefix("plugin:").unwrap_or(row));
                }
                id = plugin.parent?;
            }
            None
        };
        let mut provided: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for binding in &diagnostics.bindings {
            if binding.removing {
                continue;
            }
            let Some(slot) = owner_slot(binding.provider) else {
                continue;
            };
            if let Some(service) = catalog_service_name(catalog, &binding.key) {
                provided.entry(slot.to_owned()).or_default().insert(service);
            }
        }
        provided
    }

    async fn list(&self) -> Value {
        let record = self.state.record.lock().unwrap().clone();
        let provided = self.provided_services();
        let mut items = Vec::new();
        for name in names(&record, &self.state.defaults, self.builtins()) {
            let optional = self.state.defaults.optional.contains_key(&name)
                || record.installed.iter().any(|entry| {
                    entry.name == name && matches!(entry.source, Source::Optional { .. })
                });
            if optional && !record.installed.iter().any(|entry| entry.name == name) {
                items.push(json!({
                    "name": name,
                    "use": null,
                    "off": true,
                    "locked": self.locked(&name),
                    "candidates": [],
                    "optional": true,
                }));
                continue;
            }
            items.push({
                let choice = record.names.get(&name).cloned().unwrap_or_default();
                let used = self.using(&record, &name);
                let mut provides = provided.get(&name).cloned().unwrap_or_default();
                let mut candidates = Vec::new();
                if self.builtins().contains(&name) {
                    candidates.push(json!({"id": "builtin", "kinds": ["code"]}));
                }
                if let Some(dir) = self.state.defaults.plugins.get(&name) {
                    let kinds = match Manifest::read(dir) {
                        Ok(manifest) => {
                            if let Some(code) = &manifest.code {
                                provides.extend(code.provides.keys().cloned());
                            }
                            manifest.kinds()
                        }
                        Err(_) => Vec::new(),
                    };
                    candidates.push(json!({"id": "default", "kinds": kinds}));
                }
                for entry in record.installed.iter().filter(|entry| entry.name == name) {
                    candidates.push(
                        json!({"id": entry.id, "source": entry.source, "kinds": entry.kinds}),
                    );
                }
                let mut item = json!({
                    "name": name,
                    "use": used.as_ref().map(Use::wire),
                    "off": choice.off && !self.locked(&name),
                    "locked": self.locked(&name),
                    "candidates": candidates,
                });
                let fields = item.as_object_mut().unwrap();
                if optional {
                    fields.insert("optional".into(), json!(true));
                }
                let update_entry = match &used {
                    Some(Use::Installed(id)) => record
                        .installed(id)
                        .filter(|entry| matches!(entry.source, Source::Optional { .. })),
                    _ => None,
                }
                .or_else(|| {
                    record.installed.iter().rev().find(|entry| {
                        entry.name == name && matches!(entry.source, Source::Optional { .. })
                    })
                });
                if let Some(entry) = update_entry
                    && let Source::Optional {
                        optional: shipped_name,
                    } = &entry.source
                    && let Some(dir) = self.state.defaults.optional.get(shipped_name)
                    && let Ok(dir) = std::fs::canonicalize(dir)
                    && let Ok(manifest) = Manifest::read(&dir)
                    && let Some(version) = manifest.version
                    && Some(&version) != entry.version.as_ref()
                {
                    let mut update = json!({"version": version});
                    if let Some(error) = self
                        .state
                        .update_errors
                        .lock()
                        .unwrap()
                        .get(entry.id.as_str())
                    {
                        update["error"] = json!(error.message);
                        update["reason"] = json!(error.code);
                    }
                    fields.insert("update".into(), update);
                }
                match &used {
                    None if choice.off => {
                        fields.insert("status".into(), json!("off"));
                    }
                    None => {}
                    Some(Use::Builtin) => fields.extend(object(self.status(&name))),
                    Some(used) => {
                        match dir_of(&record, &self.state.defaults, &name, used)
                            .map(|dir| Manifest::read(&dir))
                        {
                            Some(Ok(manifest)) => {
                                if let Some(code) = &manifest.code {
                                    provides.extend(code.provides.keys().cloned());
                                    fields.extend(object(self.code_status(&name, code)));
                                }
                                let plugin = own_id(&name, used).expect("not a built-in");
                                let refused = self.owners.refused(plugin, &manifest).await;
                                if !refused.is_empty() {
                                    fields
                                        .insert("refused".into(), json!(refused_entries(&refused)));
                                }
                            }
                            Some(Err(error)) => {
                                fields.insert("status".into(), json!("failed"));
                                fields.insert("error".into(), json!(error.to_string()));
                            }
                            None => {}
                        }
                    }
                }
                if !provides.is_empty() {
                    let list: Vec<String> = provides.into_iter().collect();
                    fields.insert("provides".into(), json!(list));
                }
                item
            });
        }
        Value::Array(items)
    }
}

fn catalog_service_name(catalog: &ServiceCatalog, key: &TypeKey) -> Option<String> {
    if key.type_id() == std::any::TypeId::of::<dyn rutis_bridge::session::HostDispatch>() {
        return key.name().map(str::to_owned);
    }
    if let Some(name) = key.name() {
        return catalog
            .key(name)
            .is_some_and(|registered| registered == *key)
            .then(|| name.to_owned());
    }
    let name = dim_agent_runtime::names::name_of_type(key.type_name());
    (!matches!(
        dim_agent_runtime::names::registered_key(catalog, &name),
        Err(LoaderError::UnknownService(_))
    ))
    .then_some(name)
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

const CONTENT: [Kind; 4] = [Kind::Skills, Kind::Mcp, Kind::Hooks, Kind::Ui];

fn unresolved_message(error: &LoaderError) -> String {
    match error {
        LoaderError::OutsideInstance { name, group } => format!(
            "{error}: dim-plugin.json code.entry runs in \"process\" scope while {name:?} belongs to \"{group}\" scope; inject \"partRegistry\" in code.inject and call partRegistry.registerDefinition(\"{group}\", ...)"
        ),
        _ => error.to_string(),
    }
}

fn status_value(loader: &Loader, entry: &EntryInfo) -> Value {
    let pending = || {
        let waiting: Vec<_> = loader
            .waits(entry)
            .into_iter()
            .map(|wait| wait.service)
            .collect();
        json!({"status": "pending", "waitingFor": waiting})
    };
    match &entry.status {
        EntryStatus::Disabled => json!({"status": "off"}),
        EntryStatus::Inactive => pending(),
        EntryStatus::Unresolved(error) => {
            json!({"status": "failed", "error": unresolved_message(error)})
        }
        EntryStatus::Running(snapshot) => match snapshot.state {
            rutis::host::FiberState::Active => json!({"status": "running"}),
            rutis::host::FiberState::Failed => json!({
                "status": "failed",
                "error": snapshot.error.as_ref().map(|e| e.to_string()),
            }),
            _ => pending(),
        },
        EntryStatus::Stopped => json!({"status": "stopped"}),
        _ => json!({"status": "unknown"}),
    }
}
