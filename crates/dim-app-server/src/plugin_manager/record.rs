use super::PluginError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
};

pub const MANIFEST: &str = "dim-plugin.json";
const RECORD_VERSION: u32 = 3;
const PLAIN_VERSION: u32 = 2;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub version: u32,
    #[serde(default)]
    pub installed: Vec<Installed>,
    #[serde(default)]
    pub names: BTreeMap<String, Choice>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub source: Source,
    pub dir: PathBuf,
    pub kinds: Vec<Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Source {
    Path {
        path: PathBuf,
    },
    Git {
        git: String,
        #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        commit: String,
    },
    Optional {
        optional: String,
    },
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub use_: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Code,
    Skills,
    Mcp,
    Hooks,
    Ui,
}

impl Record {
    pub fn read(path: &Path) -> Result<Self, PluginError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: PLAIN_VERSION,
                    ..Self::default()
                });
            }
            Err(error) => return Err(unreadable(path, error)),
        };
        let mut record: Self =
            serde_json::from_slice(&bytes).map_err(|error| unreadable(path, error))?;
        if !(1..=RECORD_VERSION).contains(&record.version) {
            return Err(unreadable(
                path,
                format!("unknown version {}", record.version),
            ));
        }
        if record.version == 1 {
            if record
                .installed
                .iter()
                .any(|entry| entry.kinds.contains(&Kind::Ui))
            {
                return Err(unreadable(path, "UI content requires record version 2"));
            }
            record.version = PLAIN_VERSION;
        }
        if record.version < RECORD_VERSION && record.needs_version_3() {
            return Err(unreadable(
                path,
                "optional sources require record version 3",
            ));
        }
        Ok(record)
    }

    fn needs_version_3(&self) -> bool {
        self.installed
            .iter()
            .any(|entry| matches!(entry.source, Source::Optional { .. }) || entry.version.is_some())
    }

    pub fn write(&mut self, path: &Path) -> std::io::Result<()> {
        self.version = if self.needs_version_3() {
            RECORD_VERSION
        } else {
            PLAIN_VERSION
        };
        let existing = match std::fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if let Some(bytes) = existing {
            let current: Self = serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
            if !(1..=RECORD_VERSION).contains(&current.version) {
                return Err(std::io::Error::other("unknown plugin record version"));
            }
            match current.version {
                1 => {
                    let backup = path.with_extension("json.v1.backup");
                    match std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&backup)
                    {
                        Ok(mut file) => {
                            if let Err(error) = file.write_all(&bytes).and_then(|_| file.sync_all())
                            {
                                drop(file);
                                let _ = std::fs::remove_file(&backup);
                                return Err(error);
                            }
                        }
                        Err(error)
                            if error.kind() == std::io::ErrorKind::AlreadyExists
                                && std::fs::read(&backup)? == bytes => {}
                        Err(error) => return Err(error),
                    }
                }
                PLAIN_VERSION if self.version == RECORD_VERSION => {
                    write_atomic(&path.with_extension("json.v2.backup"), &bytes)?;
                }
                _ => {}
            }
        }
        let mut text = serde_json::to_vec_pretty(self).expect("record serializes");
        text.push(b'\n');
        write_atomic(path, &text)
    }

    pub fn installed(&self, id: &str) -> Option<&Installed> {
        self.installed.iter().find(|entry| entry.id == id)
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let directory = path.parent().expect("a record file has a directory");
    let name = path
        .file_name()
        .expect("a record file has a name")
        .to_string_lossy();
    let temporary = directory.join(format!(".{name}.{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn unreadable(path: &Path, error: impl std::fmt::Display) -> PluginError {
    PluginError::new("record_unreadable", format!("{}: {error}", path.display()))
}

#[derive(Clone, Debug, Default)]
pub struct Defaults {
    pub plugins: BTreeMap<String, PathBuf>,
    pub optional: BTreeMap<String, PathBuf>,
    pub locked: Vec<String>,
    pub runtimes: crate::plugin_manager::runtime_manager::Choices,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultsFile {
    #[serde(default)]
    plugins: BTreeMap<String, PathBuf>,
    #[serde(default)]
    optional: BTreeMap<String, PathBuf>,
    #[serde(default)]
    locked: Vec<String>,
    #[serde(default)]
    runtimes: crate::plugin_manager::runtime_manager::Choices,
}

impl Defaults {
    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let file: DefaultsFile = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        for name in file.optional.keys() {
            if file.plugins.contains_key(name) {
                return Err(format!(
                    "{name} is in both \"plugins\" and \"optional\" in {}",
                    path.display()
                ));
            }
        }
        let base = path.parent().unwrap_or(Path::new("."));
        let resolve = |plugins: BTreeMap<String, PathBuf>| {
            plugins
                .into_iter()
                .map(|(name, dir)| (name, base.join(dir)))
                .collect()
        };
        Ok(Self {
            plugins: resolve(file.plugins),
            optional: resolve(file.optional),
            locked: file.locked,
            runtimes: file.runtimes,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub version: Option<String>,
    pub dependencies: Option<String>,
    pub code: Option<Code>,
    pub skills: Option<PathBuf>,
    pub mcp: Option<PathBuf>,
    pub hooks: Option<PathBuf>,
    pub ui: Option<crate::ui::extensions::manifest::Package>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeRuntime {
    Node,
    Python,
    Binary,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Code {
    pub runtime: CodeRuntime,
    pub entry: PathBuf,
    pub inject: Vec<String>,
    pub provides: Map<String, Value>,
    pub instance_names: Map<String, Value>,
    pub config: Value,
    pub isolated: bool,
}

const MANIFEST_FIELDS: [&str; 10] = [
    "$schema",
    "name",
    "version",
    "description",
    "dependencies",
    "code",
    "skills",
    "mcp",
    "hooks",
    "ui",
];
const CODE_FIELDS: [&str; 7] = [
    "runtime",
    "entry",
    "inject",
    "provides",
    "instanceNames",
    "config",
    "isolated",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    #[serde(rename = "$schema", default)]
    #[expect(
        dead_code,
        reason = "the manifest's `$schema` is accepted and not read"
    )]
    schema: Option<String>,
    name: String,
    version: Option<String>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "the manifest's `description` is accepted and not read"
    )]
    description: Option<String>,
    dependencies: Option<String>,
    code: Option<CodeFile>,
    skills: Option<String>,
    mcp: Option<String>,
    hooks: Option<String>,
    ui: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CodeFile {
    #[serde(default)]
    runtime: Option<CodeRuntime>,
    entry: String,
    #[serde(default)]
    inject: Vec<String>,
    #[serde(default)]
    provides: Map<String, Value>,
    #[serde(default)]
    instance_names: Map<String, Value>,
    #[serde(default)]
    config: Option<Value>,
    #[serde(default)]
    isolated: Option<bool>,
}

fn invalid(field: &str, reason: impl std::fmt::Display) -> PluginError {
    PluginError::new("invalid_manifest", format!("{field}: {reason}"))
}

fn has_unknown_manifest_field(bytes: &[u8]) -> bool {
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    if root
        .keys()
        .any(|key| !MANIFEST_FIELDS.contains(&key.as_str()))
    {
        return true;
    }
    root.get("code")
        .and_then(Value::as_object)
        .is_some_and(|code| code.keys().any(|key| !CODE_FIELDS.contains(&key.as_str())))
}

impl Manifest {
    pub fn read(dir: &Path) -> Result<Self, PluginError> {
        let dir = std::fs::canonicalize(dir).map_err(|error| invalid(MANIFEST, error))?;
        let path = inside(&dir, MANIFEST, MANIFEST)?;
        let bytes = std::fs::read(&path).map_err(|error| invalid(MANIFEST, error))?;
        let file: ManifestFile = serde_json::from_slice(&bytes).map_err(|error| {
            if has_unknown_manifest_field(&bytes) {
                PluginError::new("unknown_manifest_field", format!("{MANIFEST}: {error}"))
            } else {
                invalid(MANIFEST, error)
            }
        })?;
        if file.name.is_empty() || file.name.chars().any(char::is_control) {
            return Err(invalid("name", "must be a non-empty name"));
        }
        let version = match file.version {
            Some(version) => {
                if !is_version(&version) {
                    return Err(invalid("version", "must be three dot-separated numbers"));
                }
                Some(version)
            }
            None => None,
        };
        if let Some(dependencies) = &file.dependencies {
            if dependencies != "npm" {
                return Err(invalid("dependencies", "must be \"npm\""));
            }
            for name in ["package.json", "package-lock.json"] {
                if !dir.join(name).is_file() {
                    return Err(invalid("dependencies", format!("the plugin has no {name}")));
                }
                inside(&dir, name, "dependencies")?;
            }
        }
        let code = file
            .code
            .map(|code| {
                for (service, group) in &code.instance_names {
                    if !matches!(group.as_str(), Some("session" | "branch")) {
                        return Err(invalid(
                            &format!("code.instanceNames.{service}"),
                            "must be \"session\" or \"branch\"",
                        ));
                    }
                }
                let entry = inside(&dir, &code.entry, "code.entry")?;
                if !entry.is_file() {
                    return Err(invalid("code.entry", "is not a file"));
                }
                let is_py = entry.extension().and_then(|e| e.to_str()) == Some("py");
                let runtime = match code.runtime {
                    None if is_py => CodeRuntime::Python,
                    None => CodeRuntime::Node,
                    Some(CodeRuntime::Node) if is_py => {
                        return Err(invalid("code.entry", "Node plugins cannot use a .py entry"));
                    }
                    Some(CodeRuntime::Python) if !is_py => {
                        return Err(invalid("code.entry", "Python plugins require a .py entry"));
                    }
                    Some(runtime) => runtime,
                };
                if runtime == CodeRuntime::Binary {
                    if entry.to_str().is_none() {
                        return Err(invalid("code.entry", "the path is not valid UTF-8"));
                    }
                    if dir.to_str().is_none() {
                        return Err(invalid(
                            "code.entry",
                            "the plugin directory is not valid UTF-8",
                        ));
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = std::fs::metadata(&entry)
                            .map_err(|error| invalid("code.entry", error))?
                            .permissions()
                            .mode();
                        if mode & 0o111 == 0 {
                            return Err(invalid("code.entry", "is not executable"));
                        }
                    }
                }
                let isolated = match (runtime, code.isolated) {
                    (CodeRuntime::Python, Some(true)) => {
                        return Err(invalid(
                            "code.isolated",
                            "is supported only for JavaScript/TypeScript plugins",
                        ));
                    }
                    (CodeRuntime::Binary, Some(false)) => {
                        return Err(invalid(
                            "code.isolated",
                            "binary plugins always run in their own process",
                        ));
                    }
                    (CodeRuntime::Binary, _) => true,
                    (CodeRuntime::Node, isolated) => isolated.unwrap_or(false),
                    (CodeRuntime::Python, _) => false,
                };
                Ok(Code {
                    runtime,
                    entry,
                    inject: code.inject,
                    provides: code.provides,
                    instance_names: code.instance_names,
                    config: code.config.unwrap_or_else(|| Value::Object(Map::new())),
                    isolated,
                })
            })
            .transpose()?;
        let path = |value: Option<String>, field| {
            value.map(|value| inside(&dir, &value, field)).transpose()
        };
        let skills = path(file.skills, "skills")?;
        if let Some(skills_dir) = skills.as_deref().filter(|path| path.is_dir()) {
            super::acquire::check_links(&dir, skills_dir)?;
        }
        let ui = file
            .ui
            .map(|value| {
                if let Some(root) = value.get("root").and_then(Value::as_str)
                    && let Ok(ui_root) = inside(&dir, root, "ui.root")
                    && ui_root.is_dir()
                {
                    super::acquire::check_links(&dir, &ui_root)?;
                }
                Ok::<_, PluginError>(
                    crate::ui::extensions::manifest::Package::read(&dir, value).unwrap_or_else(
                        |message| crate::ui::extensions::manifest::Package::Rejected { message },
                    ),
                )
            })
            .transpose()?;
        Ok(Self {
            name: file.name,
            version,
            dependencies: file.dependencies,
            code,
            skills,
            mcp: path(file.mcp, "mcp")?,
            hooks: path(file.hooks, "hooks")?,
            ui,
        })
    }

    pub fn require_version(self) -> Result<Self, PluginError> {
        if self.version.is_none() {
            return Err(invalid(
                "version",
                "an optional plugin must declare its version",
            ));
        }
        Ok(self)
    }

    pub fn kinds(&self) -> Vec<Kind> {
        [
            (self.code.is_some(), Kind::Code),
            (self.skills.is_some(), Kind::Skills),
            (self.mcp.is_some(), Kind::Mcp),
            (self.hooks.is_some(), Kind::Hooks),
            (self.ui.is_some(), Kind::Ui),
        ]
        .into_iter()
        .filter_map(|(present, kind)| present.then_some(kind))
        .collect()
    }
}

pub fn is_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn inside(dir: &Path, relative: &str, field: &str) -> Result<PathBuf, PluginError> {
    let path = Path::new(relative);
    if relative.is_empty() || path.is_absolute() || path.has_root() {
        return Err(invalid(field, "must be a relative path"));
    }
    let resolved = std::fs::canonicalize(dir.join(path)).map_err(|error| invalid(field, error))?;
    if !resolved.starts_with(dir) {
        return Err(invalid(field, "leaves the plugin directory"));
    }
    Ok(resolved)
}
