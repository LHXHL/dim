use super::*;

pub const LAYER: &str = "plugins";

#[derive(Clone, Debug)]
pub struct PluginError {
    pub code: &'static str,
    pub message: String,
}
impl PluginError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl From<PluginError> for RpcError {
    fn from(error: PluginError) -> Self {
        RpcError::service(error.code, error.message)
    }
}

pub(in crate::plugin_manager) fn not_found(what: &str) -> PluginError {
    PluginError::new("plugin_not_found", format!("no plugin {what:?}"))
}

pub(in crate::plugin_manager) fn packages_error(
    error: crate::plugin_manager::runtime_manager::PackagesError,
) -> PluginError {
    let code = match error.code {
        "node_unavailable" => "node_unavailable",
        _ => "dependencies_failed",
    };
    PluginError::new(code, error.message)
}

pub(in crate::plugin_manager) fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Code => "code",
        Kind::Skills => "skills",
        Kind::Mcp => "mcp",
        Kind::Hooks => "hooks",
        Kind::Ui => "ui",
    }
}

pub(in crate::plugin_manager) fn withdraw_error(errors: &[(Kind, String)]) -> PluginError {
    let message = errors
        .iter()
        .map(|(kind, error)| format!("{}: {error}", kind_name(*kind)))
        .collect::<Vec<_>>()
        .join("; ");
    PluginError::new("withdraw_failed", message)
}

pub(in crate::plugin_manager) fn cleanup_placed(dirs: &PluginsDir, placed: Option<PathBuf>) {
    if let Some(dir) = placed {
        let _ = dirs.delete(&dir);
        if let Some(parent) = dir.parent()
            && std::fs::read_dir(parent).is_ok_and(|mut d| d.next().is_none())
        {
            let _ = dirs.delete(parent);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::plugin_manager) enum Use {
    Builtin,
    Default,
    Installed(String),
}
impl Use {
    pub(in crate::plugin_manager) fn wire(&self) -> &str {
        match self {
            Use::Builtin => "builtin",
            Use::Default => "default",
            Use::Installed(id) => id,
        }
    }
}

pub(in crate::plugin_manager) fn row_id(name: &str) -> String {
    format!("plugin:{name}")
}

pub(in crate::plugin_manager) fn own_id<'a>(name: &'a str, used: &'a Use) -> Option<&'a str> {
    match used {
        Use::Installed(id) => Some(id),
        Use::Default => Some(name),
        Use::Builtin => None,
    }
}

pub(in crate::plugin_manager) fn python_package(id: &str) -> String {
    id.replace('-', "_")
}

pub(in crate::plugin_manager) fn dedicated_runtime_row(
    name: &str,
    code: &record::Code,
) -> Option<String> {
    match code.runtime {
        record::CodeRuntime::Binary => {
            Some(crate::plugin_manager::session_typescript::binary_plugin_row(name))
        }
        record::CodeRuntime::Node if code.isolated => {
            Some(crate::plugin_manager::session_typescript::isolated_node_row(name))
        }
        record::CodeRuntime::Node | record::CodeRuntime::Python => None,
    }
}

pub(in crate::plugin_manager) fn module(
    name: &str,
    id: &str,
    dir: &Path,
    manifest_name: &str,
    code: &record::Code,
) -> String {
    match code.runtime {
        record::CodeRuntime::Binary => format!(
            "{}:{manifest_name}",
            crate::plugin_manager::session_typescript::binary_plugin_row(name)
        ),
        record::CodeRuntime::Node => {
            let entry = code.entry.to_string_lossy();
            if code.isolated {
                format!(
                    "{}:{entry}",
                    crate::plugin_manager::session_typescript::isolated_node_row(name)
                )
            } else {
                entry.into_owned()
            }
        }
        record::CodeRuntime::Python => {
            let relative = code.entry.trim_prefix(dir);
            let module: Vec<_> = relative
                .with_extension("")
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            format!("py:{}.{}", python_package(id), module.join("."))
        }
    }
}
