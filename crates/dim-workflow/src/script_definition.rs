//! The `dim.workflow/script/v1` script definition boundary and saved-script
//! locations.
//!
//! A script is one UTF-8 `.js` file whose first statement is `export const
//! meta = <strict JSON>`; the rest of the file is the JavaScript body. The
//! metadata object is extracted by balanced-brace scanning and parsed as JSON,
//! so reading a definition never executes it. A run copies the original source
//! bytes, and [`ScriptDefinition::source_hash`] is the integrity check for that
//! copy.
//!
//! Saved scripts live at `<product>/workflow/scripts/<name>.js` (user) and
//! `<workspace>/.dimcode/workflows/<name>.js` (project). Project scripts are
//! enabled per workspace in `<product>/workflow/enabled.json`.

use crate::run_archive::RunSource;
use crate::storage::{self, ReadError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

pub const META_SCHEMA: &str = "dim.workflow/script/v1";
pub const ENABLED_FORMAT: &str = "dim.workflow.enabled/v1";
pub const SCRIPT_SUFFIX: &str = ".js";
pub const MAX_BODY_BYTES: usize = 256 * 1024;
pub const MAX_META_BYTES: usize = 64 * 1024;
pub const MAX_SOURCE_BYTES: usize = MAX_BODY_BYTES + MAX_META_BYTES;
pub const MAX_ARGS_BYTES: usize = 256 * 1024;
/// One stage prompt, in bytes of UTF-8.
pub const MAX_PROMPT_BYTES: usize = 32 * 1024;
pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_DESCRIPTION_CHARS: usize = 256;
pub const MAX_PHASES: usize = 32;
pub const MAX_PHASE_TITLE_CHARS: usize = 64;
pub const MAX_PHASE_DETAIL_CHARS: usize = 256;
pub const MAX_WHEN_TO_USE_CHARS: usize = 256;
pub const MAX_ENABLED_BYTES: usize = 4 * 1024 * 1024;

const USER_SCRIPTS: &str = "workflow/scripts";
const PROJECT_SCRIPTS: &str = ".dimcode/workflows";
const ENABLED_FILE: &str = "workflow/enabled.json";
const LEGACY_RUNS_FILE: &str = "workflow/runs.json";
const LEGACY_SETTINGS_FILE: &str = "workflow.json";
const LEGACY_PROJECT_SUFFIX: &str = ".yaml";

#[derive(Debug, thiserror::Error)]
pub enum ScriptDefinitionError {
    #[error("the script must be UTF-8 without a byte order mark")]
    Encoding,
    #[error("{what} exceeds {limit} bytes")]
    LimitExceeded { what: &'static str, limit: usize },
    #[error("invalid script meta: {0}")]
    Meta(String),
    #[error("invalid script arguments: {0}")]
    Args(String),
    #[error("the name {0:?} must match [a-z0-9][a-z0-9-]{{0,63}}")]
    InvalidName(String),
    #[error("the workspace {0} must be an absolute UTF-8 path")]
    Workspace(PathBuf),
    #[error("the enabled settings at {path} are invalid: {message}")]
    InvalidData { path: PathBuf, message: String },
    #[error("the enabled revision is {actual}, not the expected {expected}")]
    RevisionConflict { expected: u64, actual: u64 },
    #[error("the script {0} was not found")]
    NotFound(PathBuf),
    #[error("the script {0} already exists")]
    Exists(PathBuf),
    #[error("the project script {0} is not enabled in this workspace")]
    Disabled(String),
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

impl ScriptDefinitionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Encoding => "invalid_script",
            Self::LimitExceeded { .. } => "limit_exceeded",
            Self::Meta(_) => "invalid_meta",
            Self::Args(_) => "invalid_args",
            Self::InvalidName(_) | Self::Workspace(_) => "invalid_definition",
            Self::InvalidData { .. } => "invalid_data",
            Self::RevisionConflict { .. } => "conflict",
            Self::NotFound(_) => "definition_not_found",
            Self::Exists(_) => "definition_exists",
            Self::Disabled(_) => "definition_disabled",
            Self::Io { .. } => "storage_error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptPhase {
    pub title: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptMeta {
    pub name: String,
    pub description: String,
    pub phases: Vec<ScriptPhase>,
    pub when_to_use: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptDefinition {
    pub meta: ScriptMeta,
    pub source: String,
    pub source_hash: String,
    body_start: usize,
}

impl ScriptDefinition {
    /// Parses one `.js` definition without executing it.
    pub fn parse(bytes: &[u8]) -> Result<Self, ScriptDefinitionError> {
        if bytes.len() > MAX_SOURCE_BYTES {
            return Err(ScriptDefinitionError::LimitExceeded {
                what: "script source",
                limit: MAX_SOURCE_BYTES,
            });
        }
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            return Err(ScriptDefinitionError::Encoding);
        }
        let source = std::str::from_utf8(bytes).map_err(|_| ScriptDefinitionError::Encoding)?;
        let mut at = skip_whitespace(bytes, 0);
        for token in ["export", "const", "meta"] {
            at = skip_whitespace(
                bytes,
                token_end(bytes, at, token).ok_or_else(|| {
                    ScriptDefinitionError::Meta(
                        "the script must start with `export const meta = {...}`".into(),
                    )
                })?,
            );
        }
        if bytes.get(at) != Some(&b'=') {
            return Err(ScriptDefinitionError::Meta(
                "`export const meta` must be followed by `=`".into(),
            ));
        }
        at = skip_whitespace(bytes, at + 1);
        if bytes.get(at) != Some(&b'{') {
            return Err(ScriptDefinitionError::Meta(
                "the meta value must be a JSON object".into(),
            ));
        }
        let end = object_end(bytes, at)
            .ok_or_else(|| ScriptDefinitionError::Meta("the meta object is not closed".into()))?;
        if end - at + 1 > MAX_META_BYTES {
            return Err(ScriptDefinitionError::LimitExceeded {
                what: "script meta",
                limit: MAX_META_BYTES,
            });
        }
        let file: MetaFile = serde_json::from_slice(&bytes[at..=end]).map_err(|error| {
            ScriptDefinitionError::Meta(format!("the meta value must be strict JSON: {error}"))
        })?;
        let meta = validate_meta(file)?;
        let mut body_start = skip_whitespace(bytes, end + 1);
        if bytes.get(body_start) == Some(&b';') {
            body_start = skip_whitespace(bytes, body_start + 1);
        }
        if bytes.len() - body_start > MAX_BODY_BYTES {
            return Err(ScriptDefinitionError::LimitExceeded {
                what: "script body",
                limit: MAX_BODY_BYTES,
            });
        }
        Ok(Self {
            meta,
            source: source.to_string(),
            source_hash: source_hash(bytes),
            body_start,
        })
    }

    /// Reads and parses one saved script file.
    pub fn read(path: &Path) -> Result<Self, ScriptDefinitionError> {
        match storage::read_bounded(path, MAX_SOURCE_BYTES) {
            Ok(Some(text)) => Self::parse(text.as_bytes()),
            Ok(None) => Err(ScriptDefinitionError::NotFound(path.to_path_buf())),
            Err(ReadError::TooLarge { limit }) => Err(ScriptDefinitionError::LimitExceeded {
                what: "script source",
                limit,
            }),
            Err(ReadError::NotUtf8) => Err(ScriptDefinitionError::Encoding),
            Err(ReadError::Io(source)) => Err(ScriptDefinitionError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// The JavaScript body after the meta statement.
    pub fn body(&self) -> &str {
        &self.source[self.body_start..]
    }
}

pub fn source_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Whether `name` is a definition name: `[a-z0-9][a-z0-9-]{0,63}`.
pub fn is_valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(byte) if byte.is_ascii_lowercase() || byte.is_ascii_digit() => {}
        _ => return false,
    }
    name.len() <= MAX_NAME_CHARS
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// A legacy artifact this version keeps on disk but never reads.
///
/// Detection checks fixed paths under the product home and one flat directory
/// under the workspace; it never recurses and never opens an artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyArtifact {
    /// `<product>/workflow/runs.json`: the steps implementation's run store.
    RunsFile { path: PathBuf },
    /// `<product>/workflow.json`: the steps implementation's Settings document.
    SettingsFile { path: PathBuf },
    /// `<workspace>/.dimcode/workflows` holding `.yaml` project definitions.
    ProjectScripts { path: PathBuf, count: usize },
}

/// One legacy artifact as `workflow.list` and the startup log report it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LegacyReport {
    pub kind: &'static str,
    pub path: PathBuf,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
}

impl LegacyArtifact {
    pub fn path(&self) -> &Path {
        match self {
            Self::RunsFile { path } | Self::SettingsFile { path } => path,
            Self::ProjectScripts { path, .. } => path,
        }
    }

    /// The identity that makes one process report an artifact only once.
    pub fn key(&self) -> String {
        format!("{}:{}", self.name(), self.path().display())
    }

    /// The one-line description `workflow.list` shows and the log carries.
    pub fn describe(&self) -> String {
        match self {
            Self::RunsFile { path } => {
                format!("{} (old runs store)", path.display())
            }
            Self::SettingsFile { path } => {
                format!("{} (old workflow settings)", path.display())
            }
            Self::ProjectScripts { path, count } => format!(
                "{} ({count} old .yaml project script{})",
                path.display(),
                if *count == 1 { "" } else { "s" }
            ),
        }
    }

    /// The artifact as a reply item.
    pub fn report(&self) -> LegacyReport {
        LegacyReport {
            kind: self.name(),
            path: self.path().to_path_buf(),
            description: self.describe(),
            count: match self {
                Self::ProjectScripts { count, .. } => Some(*count),
                _ => None,
            },
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::RunsFile { .. } => "runs_file",
            Self::SettingsFile { .. } => "settings_file",
            Self::ProjectScripts { .. } => "project_scripts",
        }
    }
}

/// The legacy artifacts under one product home.
///
/// The scan is two existence checks: no directory is listed and no file is
/// opened.
pub fn legacy_product_artifacts(product: &Path) -> Vec<LegacyArtifact> {
    let mut found = Vec::new();
    let runs = product.join(LEGACY_RUNS_FILE);
    if runs.is_file() {
        found.push(LegacyArtifact::RunsFile { path: runs });
    }
    let settings = product.join(LEGACY_SETTINGS_FILE);
    if settings.is_file() {
        found.push(LegacyArtifact::SettingsFile { path: settings });
    }
    found
}

/// The legacy artifacts under one workspace.
///
/// Only the flat project script directory is read, and only to count `.yaml`
/// entries; the files themselves are never opened.
pub fn legacy_workspace_artifacts(workspace: &Path) -> Vec<LegacyArtifact> {
    if !workspace.is_absolute() {
        return Vec::new();
    }
    let directory = workspace.join(PROJECT_SCRIPTS);
    let count = match std::fs::read_dir(&directory) {
        Ok(entries) => entries
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.ends_with(LEGACY_PROJECT_SUFFIX))
            })
            .count(),
        Err(_) => 0,
    };
    if count == 0 {
        return Vec::new();
    }
    vec![LegacyArtifact::ProjectScripts {
        path: directory,
        count,
    }]
}

/// The legacy artifacts `workflow.list` reports for one product and workspace.
pub fn legacy_artifacts(product: &Path, workspace: &Path) -> Vec<LegacyArtifact> {
    let mut found = legacy_product_artifacts(product);
    found.extend(legacy_workspace_artifacts(workspace));
    found
}

/// Serializes run arguments and checks the `256 KiB` argument bound.
pub fn args_json(args: &Value) -> Result<String, ScriptDefinitionError> {
    let text = serde_json::to_string(args).map_err(|error| {
        ScriptDefinitionError::Args(format!("the arguments cannot be serialized: {error}"))
    })?;
    if text.len() > MAX_ARGS_BYTES {
        return Err(ScriptDefinitionError::LimitExceeded {
            what: "script arguments",
            limit: MAX_ARGS_BYTES,
        });
    }
    Ok(text)
}

/// The user script path `<product>/workflow/scripts/<name>.js`.
pub fn user_script_path(product: &Path, name: &str) -> Result<PathBuf, ScriptDefinitionError> {
    script_path(&product.join(USER_SCRIPTS), name)
}

/// The project script path `<workspace>/.dimcode/workflows/<name>.js`.
pub fn project_script_path(workspace: &Path, name: &str) -> Result<PathBuf, ScriptDefinitionError> {
    if !workspace.is_absolute() || workspace.to_str().is_none() {
        return Err(ScriptDefinitionError::Workspace(workspace.to_path_buf()));
    }
    script_path(&workspace.join(PROJECT_SCRIPTS), name)
}

fn script_path(directory: &Path, name: &str) -> Result<PathBuf, ScriptDefinitionError> {
    if !is_valid_name(name) {
        return Err(ScriptDefinitionError::InvalidName(name.to_string()));
    }
    Ok(directory.join(format!("{name}{SCRIPT_SUFFIX}")))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnabledConfig {
    pub format: String,
    pub revision: u64,
    pub project: BTreeMap<String, Vec<String>>,
}

impl Default for EnabledConfig {
    fn default() -> Self {
        Self {
            format: ENABLED_FORMAT.to_string(),
            revision: 0,
            project: BTreeMap::new(),
        }
    }
}

impl EnabledConfig {
    pub fn is_enabled(&self, workspace: &str, name: &str) -> bool {
        self.project
            .get(workspace)
            .is_some_and(|names| names.iter().any(|item| item == name))
    }

    fn change(&mut self, workspace: &str, name: &str, enabled: bool) -> bool {
        let names = self.project.entry(workspace.to_string()).or_default();
        if enabled {
            if names.iter().any(|item| item == name) {
                return false;
            }
            names.push(name.to_string());
            names.sort();
            return true;
        }
        let Some(index) = names.iter().position(|item| item == name) else {
            return false;
        };
        names.remove(index);
        if names.is_empty() {
            self.project.remove(workspace);
        }
        true
    }

    fn validate(&self, path: &Path) -> Result<(), ScriptDefinitionError> {
        if self.format != ENABLED_FORMAT {
            return Err(invalid_data(
                path,
                format!(
                    "the format must be {ENABLED_FORMAT:?}, not {:?}",
                    self.format
                ),
            ));
        }
        for (workspace, names) in &self.project {
            if !Path::new(workspace).is_absolute() {
                return Err(invalid_data(
                    path,
                    format!("the workspace {workspace:?} must be absolute"),
                ));
            }
            let mut seen = HashSet::new();
            for name in names {
                if !is_valid_name(name) {
                    return Err(invalid_data(
                        path,
                        format!("the name {name:?} is not a definition name"),
                    ));
                }
                if !seen.insert(name) {
                    return Err(invalid_data(
                        path,
                        format!("the name {name:?} is listed twice for {workspace:?}"),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// `<product>/workflow/enabled.json`: per-workspace project enablement.
pub struct EnabledStore {
    path: PathBuf,
}

impl EnabledStore {
    pub fn new(product: &Path) -> Self {
        Self {
            path: product.join(ENABLED_FILE),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the file; a missing file is the empty configuration.
    pub fn read(&self) -> Result<EnabledConfig, ScriptDefinitionError> {
        let text = match storage::read_bounded(&self.path, MAX_ENABLED_BYTES) {
            Ok(Some(text)) => text,
            Ok(None) => return Ok(EnabledConfig::default()),
            Err(ReadError::TooLarge { .. }) => {
                return Err(invalid_data(
                    &self.path,
                    format!("the file exceeds {MAX_ENABLED_BYTES} bytes"),
                ));
            }
            Err(ReadError::NotUtf8) => {
                return Err(invalid_data(&self.path, "the file is not UTF-8"));
            }
            Err(ReadError::Io(source)) => {
                return Err(ScriptDefinitionError::Io {
                    path: self.path.clone(),
                    source,
                });
            }
        };
        let config: EnabledConfig = serde_json::from_str(&text)
            .map_err(|error| invalid_data(&self.path, format!("the file is not JSON: {error}")))?;
        config.validate(&self.path)?;
        Ok(config)
    }

    pub fn write(&self, config: &EnabledConfig) -> Result<(), ScriptDefinitionError> {
        config.validate(&self.path)?;
        let mut bytes = serde_json::to_vec_pretty(config).map_err(|error| {
            invalid_data(
                &self.path,
                format!("the configuration cannot be serialized: {error}"),
            )
        })?;
        bytes.push(b'\n');
        if bytes.len() > MAX_ENABLED_BYTES {
            return Err(ScriptDefinitionError::LimitExceeded {
                what: "enabled settings",
                limit: MAX_ENABLED_BYTES,
            });
        }
        storage::write_atomic(&self.path, &bytes).map_err(|source| ScriptDefinitionError::Io {
            path: self.path.clone(),
            source,
        })
    }

    /// Sets one project script's enablement and returns the stored configuration.
    ///
    /// `expected_revision` makes the write conditional; a mismatch returns
    /// [`ScriptDefinitionError::RevisionConflict`] and changes nothing. The read,
    /// the check and the write are one step within this process, so callers
    /// holding the same revision cannot both store it.
    pub fn set(
        &self,
        workspace: &Path,
        name: &str,
        enabled: bool,
        expected_revision: Option<u64>,
    ) -> Result<EnabledConfig, ScriptDefinitionError> {
        let Some(workspace) = workspace.to_str().filter(|_| workspace.is_absolute()) else {
            return Err(ScriptDefinitionError::Workspace(workspace.to_path_buf()));
        };
        if !is_valid_name(name) {
            return Err(ScriptDefinitionError::InvalidName(name.to_string()));
        }
        let _management = storage::management_lock();
        let mut config = self.read()?;
        if let Some(expected) = expected_revision
            && expected != config.revision
        {
            return Err(ScriptDefinitionError::RevisionConflict {
                expected,
                actual: config.revision,
            });
        }
        if config.change(workspace, name, enabled) {
            config.revision = config.revision.saturating_add(1);
            self.write(&config)?;
        }
        Ok(config)
    }
}

fn invalid_data(path: &Path, message: impl Into<String>) -> ScriptDefinitionError {
    ScriptDefinitionError::InvalidData {
        path: path.to_path_buf(),
        message: message.into(),
    }
}

/// One saved script as the listing shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct ScriptEntry {
    pub name: String,
    pub source: RunSource,
    pub enabled: bool,
    pub description: Option<String>,
    pub when_to_use: Option<String>,
    pub phases: Vec<String>,
    pub problem: Option<ScriptProblem>,
}

/// Why a saved script cannot be read as a definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct ScriptProblem {
    pub code: String,
    pub message: String,
}

impl ScriptProblem {
    fn of(error: &ScriptDefinitionError) -> Self {
        Self {
            code: error.code().to_string(),
            message: error.to_string(),
        }
    }
}

/// One user or project script that a run can start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedScript {
    pub definition: ScriptDefinition,
    pub source: RunSource,
}

/// The script a `workflow.save` writes.
#[derive(Debug, Clone)]
pub struct SaveScript {
    pub source: RunSource,
    pub name: String,
    pub script: String,
    pub overwrite: bool,
}

/// Lists the user scripts and the workspace's project scripts.
///
/// A script that cannot be parsed is listed with its file name and its
/// problem, so the listing stays the one place a caller reads every issue. A
/// user script is enabled by its file; a project script is enabled per
/// workspace by [`EnabledStore`].
///
/// # Errors
///
/// The enabled settings must be readable and valid; a corrupt file is
/// `invalid_data` rather than an empty configuration.
pub fn list_scripts(
    product: &Path,
    workspace: &Path,
) -> Result<Vec<ScriptEntry>, ScriptDefinitionError> {
    if !product.is_absolute() {
        return Err(ScriptDefinitionError::Workspace(product.to_path_buf()));
    }
    let enabled = EnabledStore::new(product).read()?;
    let workspace_key = workspace
        .to_str()
        .filter(|_| workspace.is_absolute())
        .map(str::to_string);
    let mut entries = Vec::new();
    for (name, path) in saved_scripts(&product.join(USER_SCRIPTS))? {
        entries.push(entry(name, RunSource::User, true, &path));
    }
    if let Some(workspace_key) = workspace_key {
        for (name, path) in saved_scripts(&workspace.join(PROJECT_SCRIPTS))? {
            let on = enabled.is_enabled(&workspace_key, &name);
            entries.push(entry(name, RunSource::Project, on, &path));
        }
    }
    entries.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| rank(a.source).cmp(&rank(b.source)))
    });
    Ok(entries)
}

/// Reads the script a `workflow.start` names.
///
/// Without a `source`, a user script is preferred and the workspace's project
/// script is used when no user script has that name. A project script is
/// usable only when the workspace enables it.
pub fn resolve_script(
    product: &Path,
    workspace: &Path,
    name: &str,
    source: Option<RunSource>,
) -> Result<SavedScript, ScriptDefinitionError> {
    let user = user_script_path(product, name)?;
    let project = project_script_path(workspace, name)?;
    let project_script = || -> Result<SavedScript, ScriptDefinitionError> {
        let definition = ScriptDefinition::read(&project)?;
        let enabled = EnabledStore::new(product).read()?;
        let workspace = workspace
            .to_str()
            .ok_or_else(|| ScriptDefinitionError::Workspace(workspace.to_path_buf()))?;
        if !enabled.is_enabled(workspace, name) {
            return Err(ScriptDefinitionError::Disabled(name.to_string()));
        }
        Ok(SavedScript {
            definition,
            source: RunSource::Project,
        })
    };
    let user_script = || {
        Ok(SavedScript {
            definition: ScriptDefinition::read(&user)?,
            source: RunSource::User,
        })
    };
    match source {
        Some(RunSource::User) => user_script(),
        Some(RunSource::Project) => project_script(),
        Some(RunSource::Submit) => Err(ScriptDefinitionError::Meta(
            "a saved script is started by name, not submitted".into(),
        )),
        None if user.is_file() => user_script(),
        None if project.is_file() => project_script(),
        None => Err(ScriptDefinitionError::NotFound(user)),
    }
}

/// Writes one script, whole, to its user or project location.
///
/// The definition is parsed before anything is written, and the request name
/// must be the script's own `meta.name`. An existing file is replaced only
/// with `overwrite`; the existence check and the write are one step within this
/// process, so of two saves of a missing name exactly one stores its script.
pub fn save_script(
    product: &Path,
    workspace: &Path,
    request: SaveScript,
) -> Result<PathBuf, ScriptDefinitionError> {
    if !is_valid_name(&request.name) {
        return Err(ScriptDefinitionError::InvalidName(request.name));
    }
    let definition = ScriptDefinition::parse(request.script.as_bytes())?;
    if definition.meta.name != request.name {
        return Err(ScriptDefinitionError::Meta(format!(
            "the name {:?} is not the script's meta name {:?}",
            request.name, definition.meta.name
        )));
    }
    let path = match request.source {
        RunSource::User => user_script_path(product, &request.name)?,
        RunSource::Project => project_script_path(workspace, &request.name)?,
        RunSource::Submit => {
            return Err(ScriptDefinitionError::Meta(
                "a submitted script is not saved".into(),
            ));
        }
    };
    let _management = storage::management_lock();
    if path.exists() && !request.overwrite {
        return Err(ScriptDefinitionError::Exists(path));
    }
    storage::write_atomic(&path, request.script.as_bytes()).map_err(|source| {
        ScriptDefinitionError::Io {
            path: path.clone(),
            source,
        }
    })?;
    Ok(path)
}

/// Enables or disables one project script of `workspace` in the enabled
/// settings.
///
/// Enabling reads and parses the script first, so the settings never name a
/// script the owner would refuse to start.
pub fn enable_script(
    product: &Path,
    workspace: &Path,
    name: &str,
    enabled: bool,
    expected_revision: Option<u64>,
) -> Result<EnabledConfig, ScriptDefinitionError> {
    if enabled {
        ScriptDefinition::read(&project_script_path(workspace, name)?)?;
    }
    EnabledStore::new(product).set(workspace, name, enabled, expected_revision)
}

fn saved_scripts(directory: &Path) -> Result<Vec<(String, PathBuf)>, ScriptDefinitionError> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(ScriptDefinitionError::Io {
                path: directory.to_path_buf(),
                source,
            });
        }
    };
    let mut scripts = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| ScriptDefinitionError::Io {
            path: directory.to_path_buf(),
            source,
        })?;
        let Some(file) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(name) = file.strip_suffix(SCRIPT_SUFFIX) else {
            continue;
        };
        if !is_valid_name(name) {
            continue;
        }
        scripts.push((name.to_string(), entry.path()));
    }
    scripts.sort();
    Ok(scripts)
}

fn entry(name: String, source: RunSource, enabled: bool, path: &Path) -> ScriptEntry {
    match ScriptDefinition::read(path) {
        Ok(definition) => ScriptEntry {
            name,
            source,
            enabled,
            description: Some(definition.meta.description),
            when_to_use: definition.meta.when_to_use,
            phases: definition
                .meta
                .phases
                .into_iter()
                .map(|phase| phase.title)
                .collect(),
            problem: None,
        },
        Err(error) => ScriptEntry {
            name,
            source,
            enabled,
            description: None,
            when_to_use: None,
            phases: Vec::new(),
            problem: Some(ScriptProblem::of(&error)),
        },
    }
}

fn rank(source: RunSource) -> u8 {
    match source {
        RunSource::User => 0,
        RunSource::Project => 1,
        RunSource::Submit => 2,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetaFile {
    schema: String,
    name: String,
    description: String,
    #[serde(default)]
    phases: Vec<PhaseFile>,
    #[serde(default)]
    when_to_use: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PhaseFile {
    title: String,
    #[serde(default)]
    detail: Option<String>,
}

fn validate_meta(file: MetaFile) -> Result<ScriptMeta, ScriptDefinitionError> {
    if file.schema != META_SCHEMA {
        return Err(ScriptDefinitionError::Meta(format!(
            "the schema must be {META_SCHEMA:?}, not {:?}",
            file.schema
        )));
    }
    if !is_valid_name(&file.name) {
        return Err(ScriptDefinitionError::Meta(format!(
            "the name {:?} must match [a-z0-9][a-z0-9-]{{0,63}}",
            file.name
        )));
    }
    if !in_chars(&file.description, 1, MAX_DESCRIPTION_CHARS) {
        return Err(ScriptDefinitionError::Meta(format!(
            "the description must be 1 to {MAX_DESCRIPTION_CHARS} characters"
        )));
    }
    if file.phases.len() > MAX_PHASES {
        return Err(ScriptDefinitionError::Meta(format!(
            "phases must contain at most {MAX_PHASES} items"
        )));
    }
    let mut titles = HashSet::new();
    let mut phases = Vec::with_capacity(file.phases.len());
    for phase in file.phases {
        if !in_chars(&phase.title, 1, MAX_PHASE_TITLE_CHARS) {
            return Err(ScriptDefinitionError::Meta(format!(
                "a phase title must be 1 to {MAX_PHASE_TITLE_CHARS} characters"
            )));
        }
        if let Some(detail) = &phase.detail
            && !in_chars(detail, 1, MAX_PHASE_DETAIL_CHARS)
        {
            return Err(ScriptDefinitionError::Meta(format!(
                "a phase detail must be 1 to {MAX_PHASE_DETAIL_CHARS} characters"
            )));
        }
        if !titles.insert(phase.title.clone()) {
            return Err(ScriptDefinitionError::Meta(format!(
                "the phase title {:?} is used twice",
                phase.title
            )));
        }
        phases.push(ScriptPhase {
            title: phase.title,
            detail: phase.detail,
        });
    }
    if let Some(text) = &file.when_to_use
        && !in_chars(text, 1, MAX_WHEN_TO_USE_CHARS)
    {
        return Err(ScriptDefinitionError::Meta(format!(
            "when_to_use must be 1 to {MAX_WHEN_TO_USE_CHARS} characters"
        )));
    }
    Ok(ScriptMeta {
        name: file.name,
        description: file.description,
        phases,
        when_to_use: file.when_to_use,
    })
}

fn in_chars(text: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&text.chars().count())
}

fn skip_whitespace(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    at
}

fn token_end(bytes: &[u8], at: usize, token: &str) -> Option<usize> {
    if !bytes[at..].starts_with(token.as_bytes()) {
        return None;
    }
    let end = at + token.len();
    match bytes.get(end) {
        None => Some(end),
        Some(byte) if byte.is_ascii_whitespace() || *byte == b'=' => Some(end),
        Some(_) => None,
    }
}

fn object_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, byte) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(start + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether `value` nests no deeper than `limit` levels.
pub(crate) fn json_depth_within(value: &Value, limit: usize) -> bool {
    let mut stack = vec![(value, 1usize)];
    while let Some((value, depth)) = stack.pop() {
        if depth > limit {
            return false;
        }
        match value {
            Value::Array(items) => {
                for item in items {
                    stack.push((item, depth + 1));
                }
            }
            Value::Object(fields) => {
                for item in fields.values() {
                    stack.push((item, depth + 1));
                }
            }
            _ => {}
        }
    }
    true
}
