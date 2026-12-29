use super::PluginOperations;
use crate::methods::ManagementMethods;
use dim_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    methods::RpcError,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry, definition},
};
use dim_agent_runtime::{Names, SessionScope};
use dim_agent_types::{ToolCall, ToolResult, ToolSource};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) struct PluginTools {
    tools: Key<ToolRegistry>,
    config: Key<SessionScope>,
    methods: Key<ManagementMethods>,
    operations: Key<PluginOperations>,
}

impl PluginTools {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            tools: names.key()?,
            config: names.key()?,
            methods: names.key()?,
            operations: Key::of(),
        })
    }
}

const COMMANDS: [(&str, &str, &str); 10] = [
    (
        "list",
        "list",
        "Lists plugins by name: native Dim plugins (candidates, active use, off/locked, load status) and any active Codex/Claude compatibility plugins.",
    ),
    (
        "install",
        "install <path|git-url> [--ref R] [--id ID] [--replace SLOT] [--skill S ...] [--overwrite] [--format native|compat] [--no-enable] | install --optional <name> [--id ID] [--no-enable]",
        "Installs a native Dim plugin (dim-plugin.json) or Codex/Claude compatibility bundle (.codex-plugin/plugin.json or .claude-plugin/plugin.json) from a local directory, Git URL, GitHub owner/repo shorthand, or marketplace item@marketplace target. Format is detected automatically unless --format is specified.",
    ),
    (
        "enable",
        "enable <name> [--use ID|builtin|default] [--native|--compat]",
        "Turns a plugin name on. --use switches which plugin the name uses for native Dim plugins.",
    ),
    (
        "disable",
        "disable <name> [--native|--compat]",
        "Turns a plugin name off.",
    ),
    (
        "reload",
        "reload <name> [--native|--compat]",
        "Reloads the plugin a name uses after its files changed.",
    ),
    (
        "update",
        "update <id|name> [--ref R] [--native|--compat]",
        "Fetches the latest commit of an installed Git plugin and loads it.",
    ),
    (
        "remove",
        "remove <id|name> [--native|--compat]",
        "Removes an installed plugin. Read-only shared plugins cannot be removed.",
    ),
    (
        "marketplace",
        "marketplace <add|list|upgrade|remove|items|info|install> ...",
        "Manages Codex/Claude plugin marketplaces: add <source> [--name N] [--ref R], list, upgrade [name], remove <name>, items [marketplace] [--query Q] [--category C], info <item@marketplace>, install <item@marketplace> [--skill S ...] [--overwrite] [--no-enable].",
    ),
    (
        "config",
        "config <name> [set <key> <value>]",
        "Without set: shows the business configuration of the plugin a name uses, each Settings source it registered while running, with its user document, JSON Schema and user-only fields. A member the schema marks writeOnly (a secret) is left out of the document and its JSON Pointer listed in writeOnlySet when it holds a value. With set: replaces the top-level member <key> of that document (write <source>.<key> when the plugin has several sources) with <value>, parsed as JSON or else taken as a string; quote a value with spaces. Settings checks the schema and handles concurrent updates internally; user-only fields, and members that are or contain writeOnly ones, are changed only by the user. The plugin reads the new value when it next needs it, without a restart.",
    ),
    (
        "help",
        "help [command]",
        "Shows the commands, or one command's usage and details.",
    ),
];

fn usage(command: &str) -> Option<String> {
    COMMANDS
        .iter()
        .find(|(name, ..)| *name == command)
        .map(|(_, line, detail)| format!("Usage: {line}\n{detail}"))
}

fn commands() -> String {
    let lines: Vec<_> = COMMANDS.iter().map(|(_, line, _)| *line).collect();
    format!(
        "Commands: {}. Run `help <command>` for a command's details.",
        lines.join(" | ")
    )
}

enum Command {
    Native {
        method: &'static str,
        params: Value,
        force_native: bool,
        allow_git_fallback: bool,
    },
    Compat {
        method: &'static str,
        params: Value,
        read_only: bool,
    },
    Config {
        name: String,
        set: Option<(String, Value)>,
    },
    Help(Option<String>),
}

#[derive(Clone, Copy)]
enum Malformed {
    Usage(&'static str),
    Unknown,
}

fn words(command: &str) -> Option<Vec<String>> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    for ch in command.chars() {
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => word.get_or_insert_default().push(ch),
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                word.get_or_insert_default();
            }
            None if ch.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(ch),
        }
    }
    if quote.is_some() {
        return None;
    }
    words.extend(word);
    Some(words)
}

fn is_catalog_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_marketplace_target(value: &str) -> bool {
    if value.contains("://")
        || value.contains('/')
        || value.contains('\\')
        || value.starts_with("git@")
    {
        return false;
    }
    let Some((item, market)) = value.rsplit_once('@') else {
        return false;
    };
    is_catalog_segment(item) && is_catalog_segment(market)
}

fn is_github_shorthand(value: &str) -> bool {
    if value.contains("://")
        || value.contains('\\')
        || value.starts_with('.')
        || value.starts_with('/')
        || value.starts_with('~')
        || value.starts_with("git@")
        || value.contains(':')
    {
        return false;
    }
    let without_ref = match value.rsplit_once('@') {
        Some((prefix, reference)) if !reference.is_empty() && !reference.contains('/') => prefix,
        Some(_) => return false,
        None => value,
    };
    let mut parts = without_ref.split('/');
    let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else {
        return false;
    };
    is_catalog_segment(owner)
        && is_catalog_segment(repo)
        && parts.all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn detect_local_format(dir: &Path) -> (bool, bool) {
    let has_native = dir.join("dim-plugin.json").is_file();
    let has_compat = dir.join(".codex-plugin").join("plugin.json").is_file()
        || dir.join(".claude-plugin").join("plugin.json").is_file();
    (has_native, has_compat)
}

impl Command {
    fn parse(command: &str, cwd: &str) -> Result<Self, Malformed> {
        let words = words(command).ok_or(Malformed::Unknown)?;
        let Some((first, rest)) = words.split_first() else {
            return Err(Malformed::Unknown);
        };
        let name = COMMANDS
            .iter()
            .map(|(name, ..)| *name)
            .find(|name| name == first)
            .ok_or(Malformed::Unknown)?;
        let malformed = Malformed::Usage(name);
        let plain = |value: &String| !value.starts_with("--");
        Ok(match (name, rest) {
            ("list", []) => Command::Native {
                method: "plugin.list",
                params: json!({}),
                force_native: false,
                allow_git_fallback: false,
            },
            ("install", _) => {
                let mut source = None;
                let mut reference = None;
                let mut id = None;
                let mut replace = None;
                let mut enable = true;
                let mut optional = None;
                let mut overwrite = false;
                let mut format: Option<&str> = None;
                let mut skills: Vec<String> = Vec::new();
                let mut args = rest.iter();
                while let Some(arg) = args.next() {
                    match arg.as_str() {
                        "--ref" => reference = Some(args.next().ok_or(malformed)?),
                        "--id" => id = Some(args.next().ok_or(malformed)?),
                        "--replace" => replace = Some(args.next().ok_or(malformed)?),
                        "--optional" => optional = Some(args.next().ok_or(malformed)?),
                        "--no-enable" => enable = false,
                        "--overwrite" => overwrite = true,
                        "--skill" => skills.push(args.next().ok_or(malformed)?.clone()),
                        "--format" => {
                            let val = args.next().ok_or(malformed)?.as_str();
                            if val != "native" && val != "compat" {
                                return Err(malformed);
                            }
                            format = Some(val);
                        }
                        _ if !plain(arg) || source.is_some() => return Err(malformed),
                        _ => source = Some(arg),
                    }
                }
                if let Some(optional) = optional {
                    if source.is_some()
                        || reference.is_some()
                        || replace.is_some()
                        || !skills.is_empty()
                        || format == Some("compat")
                    {
                        return Err(malformed);
                    }
                    let mut params = json!({"source": {"optional": optional}, "enable": enable});
                    if let Some(id) = id {
                        params["id"] = json!(id);
                    }
                    if overwrite {
                        params["overwrite"] = json!(true);
                    }
                    return Ok(Command::Native {
                        method: "plugin.install",
                        params,
                        force_native: true,
                        allow_git_fallback: false,
                    });
                }
                let Some(target) = source else {
                    return Err(malformed);
                };
                if is_marketplace_target(target) {
                    if format == Some("native")
                        || id.is_some()
                        || replace.is_some()
                        || reference.is_some()
                    {
                        return Err(malformed);
                    }
                    let mut params = json!({
                        "target": target,
                        "enable": enable,
                        "overwrite": overwrite,
                    });
                    if !skills.is_empty() {
                        params["skills"] = json!(skills);
                    }
                    return Ok(Command::Compat {
                        method: "compat_marketplace.install",
                        params,
                        read_only: false,
                    });
                }
                let compat_requested = format == Some("compat") || !skills.is_empty();
                if compat_requested && (id.is_some() || replace.is_some()) {
                    return Err(malformed);
                }
                if target.contains("://") {
                    if compat_requested {
                        let mut params = json!({
                            "source": target,
                            "enable": enable,
                            "overwrite": overwrite,
                        });
                        if let Some(reference) = reference {
                            params["ref"] = json!(reference);
                        }
                        if !skills.is_empty() {
                            params["skills"] = json!(skills);
                        }
                        return Ok(Command::Compat {
                            method: "compat_plugin.install",
                            params,
                            read_only: false,
                        });
                    }
                    let source_json = match reference {
                        Some(reference) => json!({"git": target, "ref": reference}),
                        None => json!({"git": target}),
                    };
                    let mut params = json!({"source": source_json, "enable": enable});
                    if let Some(id) = id {
                        params["id"] = json!(id);
                    }
                    if let Some(slot) = replace {
                        params["replace"] = json!(slot);
                    }
                    if overwrite {
                        params["overwrite"] = json!(true);
                    }
                    return Ok(Command::Native {
                        method: "plugin.install",
                        params,
                        force_native: format == Some("native") || replace.is_some(),
                        allow_git_fallback: format != Some("native")
                            && id.is_none()
                            && replace.is_none(),
                    });
                }
                if target.starts_with("git@") {
                    if format == Some("native") || id.is_some() || replace.is_some() {
                        return Err(malformed);
                    }
                    let mut params = json!({
                        "source": target,
                        "enable": enable,
                        "overwrite": overwrite,
                    });
                    if let Some(reference) = reference {
                        params["ref"] = json!(reference);
                    }
                    if !skills.is_empty() {
                        params["skills"] = json!(skills);
                    }
                    return Ok(Command::Compat {
                        method: "compat_plugin.install",
                        params,
                        read_only: false,
                    });
                }
                let local_path = PathBuf::from(cwd).join(target);
                let local_exists = local_path.is_dir();
                if !local_exists
                    && is_github_shorthand(target)
                    && format != Some("native")
                    && id.is_none()
                    && replace.is_none()
                {
                    let mut params = json!({
                        "source": target,
                        "enable": enable,
                        "overwrite": overwrite,
                    });
                    if let Some(reference) = reference {
                        params["ref"] = json!(reference);
                    }
                    if !skills.is_empty() {
                        params["skills"] = json!(skills);
                    }
                    return Ok(Command::Compat {
                        method: "compat_plugin.install",
                        params,
                        read_only: false,
                    });
                }
                if reference.is_some() {
                    return Err(malformed);
                }
                let (has_native, has_compat) = if local_exists {
                    detect_local_format(&local_path)
                } else {
                    (false, false)
                };
                if format.is_none() && has_native && has_compat {
                    return Err(malformed);
                }
                if compat_requested
                    || (format.is_none()
                        && id.is_none()
                        && replace.is_none()
                        && has_compat
                        && !has_native)
                {
                    let mut params = json!({
                        "source": local_path,
                        "enable": enable,
                        "overwrite": overwrite,
                    });
                    if !skills.is_empty() {
                        params["skills"] = json!(skills);
                    }
                    return Ok(Command::Compat {
                        method: "compat_plugin.install",
                        params,
                        read_only: false,
                    });
                }
                let mut params = json!({"source": {"path": local_path}, "enable": enable});
                if let Some(id) = id {
                    params["id"] = json!(id);
                }
                if let Some(slot) = replace {
                    params["replace"] = json!(slot);
                }
                if overwrite {
                    params["overwrite"] = json!(true);
                }
                Command::Native {
                    method: "plugin.install",
                    params,
                    force_native: format == Some("native") || replace.is_some(),
                    allow_git_fallback: false,
                }
            }
            ("enable", _) => {
                let (mut target, mut used, mut mode) = (None, None, None);
                let mut args = rest.iter();
                while let Some(arg) = args.next() {
                    match arg.as_str() {
                        "--use" => used = Some(args.next().ok_or(malformed)?),
                        "--native" if mode.is_none() => mode = Some("native"),
                        "--compat" if mode.is_none() => mode = Some("compat"),
                        _ if !plain(arg) || target.is_some() => return Err(malformed),
                        _ => target = Some(arg),
                    }
                }
                let target = target.ok_or(malformed)?;
                if mode == Some("compat") {
                    if used.is_some() {
                        return Err(malformed);
                    }
                    Command::Compat {
                        method: "compat_plugin.enable",
                        params: json!({"name": target}),
                        read_only: false,
                    }
                } else {
                    let mut params = json!({"name": target});
                    if let Some(used) = used {
                        params["use"] = json!(used);
                    }
                    Command::Native {
                        method: "plugin.enable",
                        params,
                        force_native: mode == Some("native") || used.is_some(),
                        allow_git_fallback: false,
                    }
                }
            }
            ("disable" | "reload", _) => {
                let (mut target, mut mode) = (None, None);
                for arg in rest {
                    match arg.as_str() {
                        "--native" if mode.is_none() => mode = Some("native"),
                        "--compat" if mode.is_none() => mode = Some("compat"),
                        _ if !plain(arg) || target.is_some() => return Err(malformed),
                        _ => target = Some(arg),
                    }
                }
                let target = target.ok_or(malformed)?;
                if mode == Some("compat") {
                    let method = if name == "disable" {
                        "compat_plugin.disable"
                    } else {
                        "compat_plugin.reload"
                    };
                    Command::Compat {
                        method,
                        params: json!({"name": target}),
                        read_only: false,
                    }
                } else {
                    let method = if name == "disable" {
                        "plugin.disable"
                    } else {
                        "plugin.reload"
                    };
                    Command::Native {
                        method,
                        params: json!({"name": target}),
                        force_native: mode == Some("native"),
                        allow_git_fallback: false,
                    }
                }
            }
            ("update", _) => {
                let (mut target, mut reference, mut mode) = (None, None, None);
                let mut args = rest.iter();
                while let Some(arg) = args.next() {
                    match arg.as_str() {
                        "--ref" => reference = Some(args.next().ok_or(malformed)?),
                        "--native" if mode.is_none() => mode = Some("native"),
                        "--compat" if mode.is_none() => mode = Some("compat"),
                        _ if !plain(arg) || target.is_some() => return Err(malformed),
                        _ => target = Some(arg),
                    }
                }
                let target = target.ok_or(malformed)?;
                if mode == Some("compat") {
                    let mut params = json!({"name": target});
                    if let Some(reference) = reference {
                        params["ref"] = json!(reference);
                    }
                    Command::Compat {
                        method: "compat_plugin.update",
                        params,
                        read_only: false,
                    }
                } else {
                    let mut params = json!({"id": target});
                    if let Some(reference) = reference {
                        params["ref"] = json!(reference);
                    }
                    Command::Native {
                        method: "plugin.update",
                        params,
                        force_native: mode == Some("native"),
                        allow_git_fallback: false,
                    }
                }
            }
            ("remove", _) => {
                let (mut target, mut mode) = (None, None);
                for arg in rest {
                    match arg.as_str() {
                        "--native" if mode.is_none() => mode = Some("native"),
                        "--compat" if mode.is_none() => mode = Some("compat"),
                        _ if !plain(arg) || target.is_some() => return Err(malformed),
                        _ => target = Some(arg),
                    }
                }
                let target = target.ok_or(malformed)?;
                if mode == Some("compat") {
                    Command::Compat {
                        method: "compat_plugin.remove",
                        params: json!({"name": target}),
                        read_only: false,
                    }
                } else {
                    Command::Native {
                        method: "plugin.remove",
                        params: json!({"id": target}),
                        force_native: mode == Some("native"),
                        allow_git_fallback: false,
                    }
                }
            }
            ("marketplace", _) => Self::parse_marketplace(rest, cwd, malformed)?,
            ("config", [name]) => Command::Config {
                name: name.clone(),
                set: None,
            },
            ("config", [name, set, key, value]) if set == "set" => Command::Config {
                name: name.clone(),
                set: Some((
                    key.clone(),
                    serde_json::from_str(value).unwrap_or_else(|_| json!(value)),
                )),
            },
            ("help", []) => Command::Help(None),
            ("help", [command]) => Command::Help(Some(command.clone())),
            _ => return Err(malformed),
        })
    }

    fn parse_marketplace(
        rest: &[String],
        cwd: &str,
        malformed: Malformed,
    ) -> Result<Self, Malformed> {
        let Some((sub, args)) = rest.split_first() else {
            return Err(malformed);
        };
        let plain = |value: &String| !value.starts_with("--");
        Ok(match sub.as_str() {
            "add" => {
                let (mut source, mut name, mut reference) = (None, None, None);
                let mut iter = args.iter();
                while let Some(arg) = iter.next() {
                    match arg.as_str() {
                        "--name" => name = Some(iter.next().ok_or(malformed)?),
                        "--ref" => reference = Some(iter.next().ok_or(malformed)?),
                        _ if !plain(arg) || source.is_some() => return Err(malformed),
                        _ => source = Some(arg),
                    }
                }
                let source = source.ok_or(malformed)?;
                let resolved = if source.contains("://")
                    || source.starts_with("git@")
                    || is_github_shorthand(source)
                {
                    source.clone()
                } else {
                    PathBuf::from(cwd)
                        .join(source)
                        .to_string_lossy()
                        .into_owned()
                };
                let mut params = json!({"source": resolved});
                if let Some(name) = name {
                    params["name"] = json!(name);
                }
                if let Some(reference) = reference {
                    params["ref"] = json!(reference);
                }
                Command::Compat {
                    method: "compat_marketplace.add",
                    params,
                    read_only: false,
                }
            }
            "list" if args.is_empty() => Command::Compat {
                method: "compat_marketplace.list",
                params: json!({}),
                read_only: true,
            },
            "upgrade" => match args {
                [] => Command::Compat {
                    method: "compat_marketplace.upgrade",
                    params: json!({}),
                    read_only: false,
                },
                [name] if plain(name) => Command::Compat {
                    method: "compat_marketplace.upgrade",
                    params: json!({"name": name}),
                    read_only: false,
                },
                _ => return Err(malformed),
            },
            "remove" => match args {
                [name] if plain(name) => Command::Compat {
                    method: "compat_marketplace.remove",
                    params: json!({"name": name}),
                    read_only: false,
                },
                _ => return Err(malformed),
            },
            "items" => {
                let (mut marketplace, mut query, mut category) = (None, None, None);
                let mut iter = args.iter();
                while let Some(arg) = iter.next() {
                    match arg.as_str() {
                        "--query" | "-q" => query = Some(iter.next().ok_or(malformed)?),
                        "--category" => category = Some(iter.next().ok_or(malformed)?),
                        _ if !plain(arg) || marketplace.is_some() => return Err(malformed),
                        _ => marketplace = Some(arg),
                    }
                }
                let mut params = json!({});
                if let Some(marketplace) = marketplace {
                    params["marketplace"] = json!(marketplace);
                }
                if let Some(query) = query {
                    params["query"] = json!(query);
                }
                if let Some(category) = category {
                    params["category"] = json!(category);
                }
                Command::Compat {
                    method: "compat_marketplace.items",
                    params,
                    read_only: true,
                }
            }
            "info" => match args {
                [target] if plain(target) => Command::Compat {
                    method: "compat_marketplace.info",
                    params: json!({"target": target}),
                    read_only: true,
                },
                _ => return Err(malformed),
            },
            "install" => {
                let (mut target, mut overwrite, mut enable) = (None, false, true);
                let mut skills: Vec<String> = Vec::new();
                let mut iter = args.iter();
                while let Some(arg) = iter.next() {
                    match arg.as_str() {
                        "--skill" => skills.push(iter.next().ok_or(malformed)?.clone()),
                        "--overwrite" => overwrite = true,
                        "--no-enable" => enable = false,
                        _ if !plain(arg) || target.is_some() => return Err(malformed),
                        _ => target = Some(arg),
                    }
                }
                let target = target.ok_or(malformed)?;
                let mut params = json!({
                    "target": target,
                    "enable": enable,
                    "overwrite": overwrite,
                });
                if !skills.is_empty() {
                    params["skills"] = json!(skills);
                }
                Command::Compat {
                    method: "compat_marketplace.install",
                    params,
                    read_only: false,
                }
            }
            _ => return Err(malformed),
        })
    }

    fn read_only(&self) -> bool {
        matches!(
            self,
            Command::Native {
                method: "plugin.list",
                ..
            } | Command::Compat {
                read_only: true,
                ..
            } | Command::Help(_)
        )
    }
}

#[derive(serde::Deserialize)]
struct Input {
    command: String,
}

struct Plugin {
    operations: Arc<PluginOperations>,
    methods: Arc<ManagementMethods>,
    cwd: String,
}

impl Plugin {
    fn command(&self, call: &ToolCall) -> Result<Command, Malformed> {
        let Input { command } = serde_json::from_value(Value::Object(call.input.clone()))
            .map_err(|_| Malformed::Unknown)?;
        Command::parse(&command, &self.cwd)
    }

    async fn call_management(
        &self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let accepted = ManagementMethods::call(
            &self.methods,
            method.to_owned(),
            params,
            None,
            cancel.clone(),
            |_| {},
        )?;
        tokio::select! {
            _ = cancel.cancelled() => Err(RpcError::interrupted()),
            reply = accepted.reply => reply.unwrap_or_else(|_| Err(RpcError::reloading())),
        }
    }
}

fn rpc_error_text(error: RpcError) -> String {
    match error.data {
        Some(data) => format!("{}: {}", data.app_error, error.message),
        None => error.message,
    }
}

impl ToolHandler for Plugin {
    fn risk(&self, call: &ToolCall) -> Option<&'static str> {
        match self.command(call) {
            Ok(command) if !command.read_only() => None,
            _ => Some("read_filesystem"),
        }
    }

    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            let command = match self.command(&call) {
                Ok(command) => command,
                Err(Malformed::Usage(name)) => {
                    return Ok(ToolResult::error(usage(name).expect("a known command")));
                }
                Err(Malformed::Unknown) => return Ok(ToolResult::error(commands())),
            };
            let reply: Result<Value, String> = match command {
                Command::Compat { method, params, .. } => self
                    .call_management(method, params, &cancel)
                    .await
                    .map_err(rpc_error_text),
                Command::Native {
                    method: "plugin.list",
                    params,
                    ..
                } => match self.operations.call("plugin.list", params, &cancel).await {
                    Ok(mut native) => {
                        if let Ok(compat) = self
                            .call_management("compat_plugin.list", json!({}), &cancel)
                            .await
                            && let Some(compat_items) = compat["plugins"].as_array()
                            && !compat_items.is_empty()
                            && let Some(arr) = native.as_array_mut()
                        {
                            arr.extend(compat_items.iter().cloned());
                        }
                        Ok(native)
                    }
                    Err(error) => Err(error.to_string()),
                },
                Command::Native {
                    method: "plugin.install",
                    params,
                    allow_git_fallback,
                    ..
                } => match self
                    .operations
                    .call("plugin.install", params.clone(), &cancel)
                    .await
                {
                    Ok(value) => Ok(value),
                    Err(error) if allow_git_fallback && error.code == "invalid_manifest" => {
                        let mut compat_params = json!({
                            "source": params["source"]["git"],
                            "enable": params.get("enable").and_then(Value::as_bool).unwrap_or(true),
                        });
                        if let Some(reference) = params["source"].get("ref") {
                            compat_params["ref"] = reference.clone();
                        }
                        if params.get("overwrite").and_then(Value::as_bool) == Some(true) {
                            compat_params["overwrite"] = json!(true);
                        }
                        self.call_management("compat_plugin.install", compat_params, &cancel)
                            .await
                            .map_err(rpc_error_text)
                    }
                    Err(error) => Err(error.to_string()),
                },
                Command::Native {
                    method,
                    params,
                    force_native,
                    ..
                } => {
                    let mut routed_compat = None;
                    if !force_native
                        && matches!(
                            method,
                            "plugin.enable"
                                | "plugin.disable"
                                | "plugin.reload"
                                | "plugin.update"
                                | "plugin.remove"
                        )
                    {
                        let by_id = matches!(method, "plugin.update" | "plugin.remove");
                        let target = if by_id {
                            params["id"].as_str()
                        } else {
                            params["name"].as_str()
                        };
                        if let Some(target) = target
                            && let Ok(compat) = self
                                .call_management("compat_plugin.list", json!({}), &cancel)
                                .await
                            && compat["plugins"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .any(|item| item["name"].as_str() == Some(target))
                        {
                            let native = self
                                .operations
                                .call("plugin.list", json!({}), &cancel)
                                .await
                                .unwrap_or(Value::Null);
                            let in_native = native.as_array().into_iter().flatten().any(|item| {
                                if !by_id && item["name"].as_str() == Some(target) {
                                    true
                                } else if by_id {
                                    item["candidates"]
                                        .as_array()
                                        .into_iter()
                                        .flatten()
                                        .any(|c| c["id"].as_str() == Some(target))
                                } else {
                                    false
                                }
                            });
                            if in_native {
                                return Ok(ToolResult::error(format!(
                                    "plugin {target:?} exists in both native and compat registries; pass --native or --compat"
                                )));
                            }
                            let sub = method.trim_start_matches("plugin.");
                            let mut compat_params = json!({"name": target});
                            if let Some(reference) = params.get("ref") {
                                compat_params["ref"] = reference.clone();
                            }
                            routed_compat = Some((format!("compat_plugin.{sub}"), compat_params));
                        }
                    }
                    match routed_compat {
                        Some((compat_method, compat_params)) => self
                            .call_management(&compat_method, compat_params, &cancel)
                            .await
                            .map_err(rpc_error_text),
                        None => self
                            .operations
                            .call(method, params, &cancel)
                            .await
                            .map_err(|error| error.to_string()),
                    }
                }
                Command::Config { name, set } => self.operations.config(&name, set, &cancel).await,
                Command::Help(None) => return Ok(ToolResult::text(commands())),
                Command::Help(Some(name)) => {
                    return Ok(match usage(&name) {
                        Some(usage) => ToolResult::text(usage),
                        None => ToolResult::error(commands()),
                    });
                }
            };
            Ok(match reply {
                Ok(mut reply) => {
                    super::management::without_reasons(&mut reply);
                    ToolResult::text(reply.to_string())
                }
                Err(error) => ToolResult::error(error),
            })
        })
    }
}

impl DynPlugin for PluginTools {
    fn name(&self) -> &str {
        "PluginTools"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.tools.erase(),
            self.config.erase(),
            self.methods.erase(),
            self.operations.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let registry = ctx.require_at(&self.tools)?;
            let methods = ctx.require_at(&self.methods)?;
            let operations = ctx.require_at(&self.operations)?;
            let config = Arc::new(
                ctx.require_at(&self.config)?
                    .describe()
                    .map_err(|error| {
                        rutis::Error::msg(format!("Session description unavailable: {error}"))
                    })?
                    .config,
            );
            let mut definition = definition(
                "plugin",
                &format!("Manage Dim plugins. {}", commands()),
                json!({"type": "object", "required": ["command"], "additionalProperties": false,
                    "properties": {"command": {"type": "string", "description": "A plugin command, such as `list` or `help install`"}}}),
            );
            definition.source = ToolSource::Extension;
            definition.risk = Some("persistent_configuration".into());
            ToolRegistry::register_contribution(
                &registry,
                ctx,
                ToolContribution {
                    definition,
                    handler: Arc::new(Plugin {
                        operations,
                        methods,
                        cwd: config.cwd.clone(),
                    }),
                },
            )?;
            Ok(Effect::Done)
        })
    }
}
