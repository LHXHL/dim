use crate::commands::plugin_dev;
use crate::model::session::PluginAction;
use crate::{
    Result,
    client::{Client, RpcError},
    sanitize::{safe, safe_line},
};
use dim_client::Message;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

const USAGE: &str = "Use plugin list | slots [--json] | init <dir> [--template tool|slot|ui|pack] [--slot <SLOT>] [--force] | check [dir] [--json] | inspect <path|id> [--json] | install <path|git-url|owner/repo|item@marketplace> [--ref R] [--id ID] [--replace SLOT] [--skill S ...] [--overwrite] [--format native|compat] [--no-enable] | install --optional <name> [--id ID] [--overwrite] [--no-enable] | enable <name> [--use ID|builtin|default] [--native|--compat] | disable <name> [--native|--compat] | reload <name> [--native|--compat] | update <id|name> [--ref R] [--native|--compat] | check-update [name] | remove <id|name> [--native|--compat] | marketplace <add|list|upgrade|remove|items|info|install> ...";
const MARKETPLACE_USAGE: &str = "Use plugin marketplace add <path|git-url|owner/repo> [--name N] [--ref R] | list | upgrade [name] | remove <name> | items [marketplace] [--query Q] [--category C] | info <item@marketplace> | install <item@marketplace> [--skill S ...] [--overwrite] [--no-enable]";

const COMPAT_READY_TIMEOUT: Duration = Duration::from_secs(15);
const COMPAT_NODE_INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const COMPAT_POLL_INTERVAL: Duration = Duration::from_millis(200);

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

fn detect_metadata_subdir(target: &str, local_path: &Path, subcommand: &str) -> Option<String> {
    if !local_path.is_dir() {
        return None;
    }
    let (has_native, has_compat) = detect_local_format(local_path);
    if has_native || has_compat {
        return None;
    }
    let target_path = Path::new(target);
    let dir_name = target_path
        .file_name()
        .or_else(|| local_path.file_name())
        .and_then(|name| name.to_str())?;
    if !matches!(dir_name, ".claude-plugin" | ".codex-plugin") {
        return None;
    }
    let trimmed = target.trim_end_matches(['/', '\\']);
    let display_target = if trimmed.is_empty() { target } else { trimmed };
    let suggested_root = match target_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_string_lossy().into_owned(),
        _ if target_path.file_name().is_some() => ".".to_owned(),
        _ => local_path
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
            .unwrap_or_else(|| "..".to_owned()),
    };
    Some(format!(
        "{display_target:?} is a plugin metadata subdirectory; pass the package root instead:\n  dimcode plugin {subcommand} {}",
        safe(&suggested_root),
    ))
}

pub(crate) fn parse(
    args: &mut dyn Iterator<Item = String>,
) -> std::result::Result<(String, Value), String> {
    let command = args.next().ok_or(USAGE)?;
    let rest: Vec<String> = args.collect();
    match command.as_str() {
        "list" if rest.is_empty() => Ok(("plugin.list".into(), json!({}))),
        "slots" => plugin_dev::parse_slots(rest),
        "init" => plugin_dev::parse_init(rest),
        "check" => plugin_dev::parse_check(rest),
        "inspect" => parse_inspect(rest),
        "install" => parse_install(rest),
        "enable" => parse_enable(rest),
        "disable" | "reload" => parse_named_toggle(&command, rest),
        "update" => parse_update(rest),
        "check-update" => match rest.as_slice() {
            [] => Ok(("compat_plugin.check_update".into(), json!({}))),
            [name] if !name.starts_with("--") => {
                Ok(("compat_plugin.check_update".into(), json!({"name": name})))
            }
            _ => Err(USAGE.into()),
        },
        "remove" => parse_remove(rest),
        "marketplace" => parse_marketplace(rest),
        _ => Err(USAGE.into()),
    }
}

fn parse_install(rest: Vec<String>) -> std::result::Result<(String, Value), String> {
    let mut source = None;
    let mut optional = None;
    let mut reference = None;
    let mut id = None;
    let mut replace = None;
    let mut enable = true;
    let mut overwrite = false;
    let mut format: Option<String> = None;
    let mut skills: Vec<String> = Vec::new();
    let mut iter = rest.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--ref" => reference = Some(iter.next().ok_or(USAGE)?),
            "--id" => id = Some(iter.next().ok_or(USAGE)?),
            "--replace" => replace = Some(iter.next().ok_or(USAGE)?),
            "--optional" => optional = Some(iter.next().ok_or(USAGE)?),
            "--no-enable" => enable = false,
            "--overwrite" => overwrite = true,
            "--skill" => skills.push(iter.next().ok_or(USAGE)?),
            "--format" => {
                let value = iter.next().ok_or(USAGE)?;
                if value != "native" && value != "compat" {
                    return Err("--format must be native or compat".into());
                }
                format = Some(value);
            }
            value if value.starts_with("--") || source.is_some() => return Err(USAGE.into()),
            value => source = Some(value.to_owned()),
        }
    }

    if let Some(opt_name) = optional {
        if source.is_some()
            || !skills.is_empty()
            || replace.is_some()
            || format.as_deref() == Some("compat")
        {
            return Err(USAGE.into());
        }
        if reference.is_some() {
            return Err("--ref applies to a Git URL".into());
        }
        let mut params = json!({"source": {"optional": opt_name}, "enable": enable});
        if let Some(id) = id {
            params["id"] = json!(id);
        }
        if overwrite {
            params["overwrite"] = json!(true);
        }
        return Ok(("plugin.install".into(), strip_nulls(params)));
    }

    let Some(target) = source else {
        return Err(USAGE.into());
    };

    if is_marketplace_target(&target) {
        if format.as_deref() == Some("native")
            || id.is_some()
            || replace.is_some()
            || reference.is_some()
        {
            return Err(USAGE.into());
        }
        let mut params = json!({
            "target": target,
            "enable": enable,
            "overwrite": overwrite,
        });
        if !skills.is_empty() {
            params["skills"] = json!(skills);
        }
        return Ok(("compat_marketplace.install".into(), strip_nulls(params)));
    }

    let compat_requested = format.as_deref() == Some("compat") || !skills.is_empty();
    if compat_requested && id.is_some() {
        return Err("--id applies only to native Dim plugins".into());
    }
    if compat_requested && replace.is_some() {
        return Err("--replace applies only to native Dim plugins".into());
    }

    if target.contains("://") {
        if compat_requested {
            let mut params = json!({
                "source": target,
                "ref": reference,
                "enable": enable,
                "overwrite": overwrite,
            });
            if !skills.is_empty() {
                params["skills"] = json!(skills);
            }
            return Ok(("compat_plugin.install".into(), strip_nulls(params)));
        }
        let mut params = json!({
            "source": {"git": target, "ref": reference},
            "enable": enable,
        });
        if let Some(id) = id {
            params["id"] = json!(id);
        }
        if let Some(slot) = replace {
            params["replace"] = json!(slot);
            params["__format"] = json!("native");
        }
        if overwrite {
            params["overwrite"] = json!(true);
        }
        if format.as_deref() == Some("native") {
            params["__format"] = json!("native");
        }
        return Ok(("plugin.install".into(), strip_nulls(params)));
    }

    if target.starts_with("git@") {
        if format.as_deref() == Some("native") || id.is_some() || replace.is_some() {
            return Err("native Git installs require https:// or ssh:// URLs".into());
        }
        let mut params = json!({
            "source": target,
            "ref": reference,
            "enable": enable,
            "overwrite": overwrite,
        });
        if !skills.is_empty() {
            params["skills"] = json!(skills);
        }
        return Ok(("compat_plugin.install".into(), strip_nulls(params)));
    }

    let local_path = std::env::current_dir()
        .map_err(|error| error.to_string())?
        .join(&target);
    if let Some(error) = detect_metadata_subdir(&target, &local_path, "install") {
        return Err(error);
    }
    let local_exists = local_path.is_dir();

    if !local_exists
        && is_github_shorthand(&target)
        && format.as_deref() != Some("native")
        && id.is_none()
        && replace.is_none()
    {
        let mut params = json!({
            "source": target,
            "ref": reference,
            "enable": enable,
            "overwrite": overwrite,
        });
        if !skills.is_empty() {
            params["skills"] = json!(skills);
        }
        return Ok(("compat_plugin.install".into(), strip_nulls(params)));
    }

    if reference.is_some() {
        return Err("--ref applies to a Git URL".into());
    }

    let (has_native, has_compat) = if local_exists {
        detect_local_format(&local_path)
    } else {
        (false, false)
    };

    if format.is_none() && has_native && has_compat {
        return Err(
            "directory contains both dim-plugin.json and a Codex/Claude manifest; pass --format native or --format compat"
                .into(),
        );
    }

    if compat_requested
        || (format.is_none() && id.is_none() && replace.is_none() && has_compat && !has_native)
    {
        let mut params = json!({
            "source": local_path,
            "enable": enable,
            "overwrite": overwrite,
        });
        if !skills.is_empty() {
            params["skills"] = json!(skills);
        }
        return Ok(("compat_plugin.install".into(), strip_nulls(params)));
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
    Ok(("plugin.install".into(), strip_nulls(params)))
}

fn parse_enable(rest: Vec<String>) -> std::result::Result<(String, Value), String> {
    let mut name = None;
    let mut use_ = None;
    let mut mode: Option<&'static str> = None;
    let mut iter = rest.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--use" => use_ = Some(iter.next().ok_or(USAGE)?),
            "--native" if mode.is_none() => mode = Some("native"),
            "--compat" if mode.is_none() => mode = Some("compat"),
            value if value.starts_with("--") || name.is_some() => return Err(USAGE.into()),
            value => name = Some(value.to_owned()),
        }
    }
    let Some(name) = name else {
        return Err(USAGE.into());
    };
    if mode == Some("compat") {
        if use_.is_some() {
            return Err("--use applies only to native Dim plugins".into());
        }
        return Ok(("compat_plugin.enable".into(), json!({"name": name})));
    }
    let mut params = json!({"name": name, "use": use_});
    if mode == Some("native") {
        params["__native"] = json!(true);
    }
    Ok(("plugin.enable".into(), strip_nulls(params)))
}

fn parse_named_toggle(
    command: &str,
    rest: Vec<String>,
) -> std::result::Result<(String, Value), String> {
    let mut name = None;
    let mut mode: Option<&'static str> = None;
    for arg in rest {
        match arg.as_str() {
            "--native" if mode.is_none() => mode = Some("native"),
            "--compat" if mode.is_none() => mode = Some("compat"),
            value if value.starts_with("--") || name.is_some() => return Err(USAGE.into()),
            value => name = Some(value.to_owned()),
        }
    }
    let Some(name) = name else {
        return Err(USAGE.into());
    };
    if mode == Some("compat") {
        return Ok((format!("compat_plugin.{command}"), json!({"name": name})));
    }
    let mut params = json!({"name": name});
    if mode == Some("native") {
        params["__native"] = json!(true);
    }
    Ok((format!("plugin.{command}"), params))
}

fn parse_update(rest: Vec<String>) -> std::result::Result<(String, Value), String> {
    let mut target = None;
    let mut reference = None;
    let mut mode: Option<&'static str> = None;
    let mut iter = rest.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--ref" => reference = Some(iter.next().ok_or(USAGE)?),
            "--native" if mode.is_none() => mode = Some("native"),
            "--compat" if mode.is_none() => mode = Some("compat"),
            value if value.starts_with("--") || target.is_some() => return Err(USAGE.into()),
            value => target = Some(value.to_owned()),
        }
    }
    let Some(target) = target else {
        return Err(USAGE.into());
    };
    if mode == Some("compat") {
        return Ok((
            "compat_plugin.update".into(),
            strip_nulls(json!({"name": target, "ref": reference})),
        ));
    }
    let mut params = json!({"id": target, "ref": reference});
    if mode == Some("native") {
        params["__native"] = json!(true);
    }
    Ok(("plugin.update".into(), strip_nulls(params)))
}

fn parse_remove(rest: Vec<String>) -> std::result::Result<(String, Value), String> {
    let mut target = None;
    let mut mode: Option<&'static str> = None;
    for arg in rest {
        match arg.as_str() {
            "--native" if mode.is_none() => mode = Some("native"),
            "--compat" if mode.is_none() => mode = Some("compat"),
            value if value.starts_with("--") || target.is_some() => return Err(USAGE.into()),
            value => target = Some(value.to_owned()),
        }
    }
    let Some(target) = target else {
        return Err(USAGE.into());
    };
    if mode == Some("compat") {
        return Ok(("compat_plugin.remove".into(), json!({"name": target})));
    }
    let mut params = json!({"id": target});
    if mode == Some("native") {
        params["__native"] = json!(true);
    }
    Ok(("plugin.remove".into(), params))
}

fn parse_marketplace(rest: Vec<String>) -> std::result::Result<(String, Value), String> {
    let mut iter = rest.into_iter();
    let sub = iter.next().ok_or(MARKETPLACE_USAGE)?;
    match sub.as_str() {
        "add" => {
            let mut source = None;
            let mut name = None;
            let mut reference = None;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--name" => name = Some(iter.next().ok_or(MARKETPLACE_USAGE)?),
                    "--ref" => reference = Some(iter.next().ok_or(MARKETPLACE_USAGE)?),
                    value if value.starts_with("--") || source.is_some() => {
                        return Err(MARKETPLACE_USAGE.into());
                    }
                    value => source = Some(value.to_owned()),
                }
            }
            let Some(source) = source else {
                return Err(MARKETPLACE_USAGE.into());
            };
            let resolved_source = if source.contains("://")
                || source.starts_with("git@")
                || is_github_shorthand(&source)
            {
                source
            } else {
                std::env::current_dir()
                    .map_err(|error| error.to_string())?
                    .join(&source)
                    .to_string_lossy()
                    .into_owned()
            };
            Ok((
                "compat_marketplace.add".into(),
                strip_nulls(json!({"source": resolved_source, "name": name, "ref": reference})),
            ))
        }
        "list" if iter.next().is_none() => Ok(("compat_marketplace.list".into(), json!({}))),
        "upgrade" => {
            let remaining: Vec<String> = iter.collect();
            match remaining.as_slice() {
                [] => Ok(("compat_marketplace.upgrade".into(), json!({}))),
                [name] if !name.starts_with("--") => {
                    Ok(("compat_marketplace.upgrade".into(), json!({"name": name})))
                }
                _ => Err(MARKETPLACE_USAGE.into()),
            }
        }
        "remove" => {
            let remaining: Vec<String> = iter.collect();
            match remaining.as_slice() {
                [name] if !name.starts_with("--") => {
                    Ok(("compat_marketplace.remove".into(), json!({"name": name})))
                }
                _ => Err(MARKETPLACE_USAGE.into()),
            }
        }
        "items" => {
            let mut marketplace = None;
            let mut query = None;
            let mut category = None;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--query" | "-q" => query = Some(iter.next().ok_or(MARKETPLACE_USAGE)?),
                    "--category" => category = Some(iter.next().ok_or(MARKETPLACE_USAGE)?),
                    value if value.starts_with("--") || marketplace.is_some() => {
                        return Err(MARKETPLACE_USAGE.into());
                    }
                    value => marketplace = Some(value.to_owned()),
                }
            }
            Ok((
                "compat_marketplace.items".into(),
                strip_nulls(json!({
                    "marketplace": marketplace,
                    "query": query,
                    "category": category,
                })),
            ))
        }
        "info" => {
            let remaining: Vec<String> = iter.collect();
            match remaining.as_slice() {
                [target] if !target.starts_with("--") => {
                    Ok(("compat_marketplace.info".into(), json!({"target": target})))
                }
                _ => Err(MARKETPLACE_USAGE.into()),
            }
        }
        "install" => {
            let mut target = None;
            let mut skills: Vec<String> = Vec::new();
            let mut overwrite = false;
            let mut enable = true;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--skill" => skills.push(iter.next().ok_or(MARKETPLACE_USAGE)?),
                    "--overwrite" => overwrite = true,
                    "--no-enable" => enable = false,
                    value if value.starts_with("--") || target.is_some() => {
                        return Err(MARKETPLACE_USAGE.into());
                    }
                    value => target = Some(value.to_owned()),
                }
            }
            let Some(target) = target else {
                return Err(MARKETPLACE_USAGE.into());
            };
            let mut params = json!({
                "target": target,
                "enable": enable,
                "overwrite": overwrite,
            });
            if !skills.is_empty() {
                params["skills"] = json!(skills);
            }
            Ok(("compat_marketplace.install".into(), strip_nulls(params)))
        }
        _ => Err(MARKETPLACE_USAGE.into()),
    }
}

pub(crate) fn call(action: &PluginAction) -> (&'static str, Value) {
    match action {
        PluginAction::Enable(name) => ("plugin.enable", json!({"name": name})),
        PluginAction::Disable(name) => ("plugin.disable", json!({"name": name})),
        PluginAction::Reload(name) => ("plugin.reload", json!({"name": name})),
        PluginAction::Install(path) => ("plugin.install", json!({"source": {"path": path}})),
        PluginAction::InstallOptional(name) => {
            ("plugin.install", json!({"source": {"optional": name}}))
        }
    }
}

fn strip_nulls(mut value: Value) -> Value {
    if let Value::Object(map) = &mut value {
        map.retain(|_, field| !field.is_null());
        for field in map.values_mut() {
            *field = strip_nulls(field.take());
        }
    }
    value
}

async fn send_rpc(
    client: &mut Client,
    method: &str,
    params: Value,
) -> std::result::Result<Value, RpcError> {
    let id = client
        .send(method, params)
        .await
        .map_err(|error| RpcError {
            code: -32603,
            message: error.to_string(),
            data: None,
        })?;
    loop {
        match client.next().await {
            Ok(Message::Response {
                id: received,
                result,
            }) if received == id => return result,
            Ok(Message::Notice {
                method: notice,
                params,
            }) if notice == "management.progress" && params["id"].as_u64() == Some(id) => {
                if let Some(phase) = params["data"]["phase"].as_str() {
                    eprintln!("{}...", safe(phase));
                }
            }
            Ok(_) => {}
            Err(error) => {
                return Err(RpcError {
                    code: -32603,
                    message: error.to_string(),
                    data: None,
                });
            }
        }
    }
}

fn rpc_app_error(error: &RpcError) -> Option<&str> {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("appError"))
        .and_then(Value::as_str)
}

fn is_method_unavailable(error: &RpcError) -> bool {
    matches!(
        rpc_app_error(error),
        Some("unknown_method" | "service_reloading" | "service_unavailable")
    ) || error.code == -32601
}

async fn ensure_compat_ready(client: &mut Client) -> Result<()> {
    match send_rpc(client, "compat_plugin.list", json!({})).await {
        Ok(_) => return Ok(()),
        Err(error) if !is_method_unavailable(&error) => return Err(error.into()),
        Err(_) => {}
    }

    let plugins = send_rpc(client, "plugin.list", json!({})).await?;
    let entry = plugins
        .as_array()
        .and_then(|items| items.iter().find(|item| item["name"] == "compat-plugins"));

    let mut installing_node = false;
    if let Some(entry) = entry {
        if entry["off"] == true {
            return Err(
                "compat-plugins is disabled; enable it with: dimcode plugin enable compat-plugins"
                    .into(),
            );
        }
        if entry["status"] == "failed" {
            let detail = entry["error"].as_str().unwrap_or("unknown failure");
            return Err(format!("compat-plugins failed to start: {}", safe(detail)).into());
        }
        let waiting_for_node = entry["waitingFor"].as_array().is_some_and(|waits| {
            waits.iter().any(|wait| {
                wait.as_str()
                    .is_some_and(|name| name.contains("node") || name.contains("Node"))
            })
        });
        if waiting_for_node {
            eprintln!("Installing Node runtime for compat-plugins...");
            let _ = send_rpc(client, "runtime.install", json!({"name": "node"})).await?;
            installing_node = true;
        }
    }

    let timeout = if installing_node {
        COMPAT_NODE_INSTALL_TIMEOUT
    } else {
        COMPAT_READY_TIMEOUT
    };
    let deadline = Instant::now() + timeout;
    loop {
        match send_rpc(client, "compat_plugin.list", json!({})).await {
            Ok(_) => return Ok(()),
            Err(error) if !is_method_unavailable(&error) => return Err(error.into()),
            Err(_) if Instant::now() >= deadline => {
                return Err(
                    "compat-plugins did not become ready in time; inspect status with: dimcode plugin list"
                        .into(),
                );
            }
            Err(_) => {
                if installing_node
                    && let Ok(runtimes) = send_rpc(client, "runtime.list", json!({})).await
                    && let Some(node) = runtimes
                        .as_array()
                        .and_then(|items| items.iter().find(|item| item["name"] == "node"))
                    && node["status"] == "failed"
                {
                    let reason = node["reason"].as_str().unwrap_or("unknown error");
                    return Err(format!(
                        "Node runtime installation failed for compat-plugins: {}",
                        safe(reason)
                    )
                    .into());
                }
                tokio::time::sleep(COMPAT_POLL_INTERVAL).await;
            }
        }
    }
}

async fn call_compat(client: &mut Client, method: &str, params: Value) -> Result<Value> {
    match send_rpc(client, method, params.clone()).await {
        Ok(value) => Ok(value),
        Err(error) if is_method_unavailable(&error) => {
            ensure_compat_ready(client).await?;
            Ok(send_rpc(client, method, params).await?)
        }
        Err(error) => Err(error.into()),
    }
}

fn native_owns(plugins: &Value, target: &str, by_id: bool) -> bool {
    plugins.as_array().into_iter().flatten().any(|item| {
        if !by_id && item["name"].as_str() == Some(target) {
            return true;
        }
        if by_id {
            item["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|candidate| candidate["id"].as_str() == Some(target))
        } else {
            false
        }
    })
}

fn compat_owns(compat_list: &Value, target: &str) -> bool {
    compat_list["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| item["name"].as_str() == Some(target))
}

pub(crate) fn is_offline(method: &str) -> bool {
    matches!(method, "plugin.init" | "plugin.check")
}

pub(crate) fn run_offline(method: &str, params: &Value, json_flag: bool) -> Result<i32> {
    let mut params = params.clone();
    if json_flag && let Some(obj) = params.as_object_mut() {
        obj.insert("__json".into(), Value::Bool(true));
    }
    match method {
        "plugin.init" => plugin_dev::run_init(&params),
        "plugin.check" => plugin_dev::run_check(&params),
        _ => Err(USAGE.into()),
    }
}

pub(crate) async fn run(client: &mut Client, method: &str, mut params: Value) -> Result<i32> {
    let force_native = params
        .as_object_mut()
        .and_then(|obj| obj.remove("__native"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let force_format = params
        .as_object_mut()
        .and_then(|obj| obj.remove("__format"))
        .and_then(|v| v.as_str().map(str::to_owned));
    let json_out = params
        .as_object_mut()
        .and_then(|obj| obj.remove("__json"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if method == "plugin.slots" {
        let native = send_rpc(client, "plugin.list", json!({})).await?;
        return plugin_dev::print_slots(&native, json_out);
    }

    if method == "plugin.inspect" {
        return run_inspect(client, params).await;
    }

    if method == "plugin.list" {
        let native = send_rpc(client, "plugin.list", json!({})).await?;
        for item in native.as_array().into_iter().flatten() {
            println!("{}", list_line(item));
        }
        if let Ok(compat) = send_rpc(client, "compat_plugin.list", json!({})).await {
            let items = compat["plugins"].as_array().cloned().unwrap_or_default();
            if !items.is_empty() {
                println!("\nCompat plugins (Codex / Claude):");
                for item in &items {
                    println!("{}", compat_list_line(item));
                }
            }
            for warning in compat["scanWarnings"].as_array().into_iter().flatten() {
                if let Some(text) = warning.as_str() {
                    eprintln!("compat warning: {}", safe_line(text));
                }
            }
        }
        return Ok(0);
    }

    if method.starts_with("compat_plugin.") || method.starts_with("compat_marketplace.") {
        let result = call_compat(client, method, params).await?;
        print_compat_result(method, &result);
        return Ok(0);
    }

    if method == "plugin.install"
        && force_format.as_deref() != Some("native")
        && params.get("id").is_none()
        && params["source"].get("git").is_some()
    {
        match send_rpc(client, method, params.clone()).await {
            Ok(result) => {
                println!("{}", summary(method, &result));
                report_unrunnable_hooks(client, &result).await;
                return Ok(0);
            }
            Err(error) if rpc_app_error(&error) == Some("invalid_manifest") => {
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
                let result = call_compat(client, "compat_plugin.install", compat_params).await?;
                print_compat_result("compat_plugin.install", &result);
                return Ok(0);
            }
            Err(error) => return Err(error.into()),
        }
    }

    if !force_native
        && matches!(
            method,
            "plugin.enable"
                | "plugin.disable"
                | "plugin.reload"
                | "plugin.update"
                | "plugin.remove"
        )
        && params.get("use").is_none()
    {
        let by_id = matches!(method, "plugin.update" | "plugin.remove");
        let target = if by_id {
            params["id"].as_str()
        } else {
            params["name"].as_str()
        };
        if let Some(target) = target
            && let Ok(compat) = send_rpc(client, "compat_plugin.list", json!({})).await
            && compat_owns(&compat, target)
        {
            let native = send_rpc(client, "plugin.list", json!({})).await?;
            if native_owns(&native, target, by_id) {
                return Err(format!(
                    "plugin {:?} exists in both native and compat registries; pass --native or --compat",
                    safe(target)
                )
                .into());
            }
            let sub = method.trim_start_matches("plugin.");
            let mut compat_params = json!({"name": target});
            if let Some(reference) = params.get("ref") {
                compat_params["ref"] = reference.clone();
            }
            let compat_method = format!("compat_plugin.{sub}");
            let result = call_compat(client, &compat_method, compat_params).await?;
            print_compat_result(&compat_method, &result);
            return Ok(0);
        }
    }

    let result = send_rpc(client, method, params).await?;
    println!("{}", summary(method, &result));
    if method == "plugin.install" {
        report_unrunnable_hooks(client, &result).await;
    }
    Ok(0)
}

fn print_compat_result(method: &str, result: &Value) {
    match method {
        "compat_plugin.install" | "compat_marketplace.install" => {
            if let Some(plugin) = result.get("plugin") {
                println!("installed {}", compat_list_line(plugin));
            } else {
                println!("{}", summary(method, result));
            }
            if let Some(selection) = result.get("skillSelection").filter(|v| !v.is_null()) {
                let enabled = selection["enabledSkills"]
                    .as_array()
                    .map(|a| a.len())
                    .unwrap_or(0);
                let disabled = selection["disabledSkills"]
                    .as_array()
                    .map(|a| a.len())
                    .unwrap_or(0);
                println!("  skills: {enabled} enabled, {disabled} disabled");
                for warning in selection["warnings"].as_array().into_iter().flatten() {
                    if let Some(text) = warning.as_str() {
                        eprintln!("  warning: {}", safe_line(text));
                    }
                }
            }
        }
        "compat_plugin.check_update" => {
            if let Some(updates) = result["updates"].as_array() {
                for entry in updates {
                    println!(
                        "{}  status={}{}",
                        text(&entry["name"]),
                        text(&entry["status"]),
                        entry["reason"]
                            .as_str()
                            .map(|r| format!("  ({})", safe(r)))
                            .unwrap_or_default()
                    );
                }
            } else {
                println!(
                    "{}  status={}{}",
                    text(&result["name"]),
                    text(&result["status"]),
                    result["reason"]
                        .as_str()
                        .map(|r| format!("  ({})", safe(r)))
                        .unwrap_or_default()
                );
            }
        }
        "compat_plugin.enable"
        | "compat_plugin.disable"
        | "compat_plugin.reload"
        | "compat_plugin.update" => {
            if result.get("name").is_some() && result.get("format").is_some() {
                let verb = match method {
                    "compat_plugin.enable" => "enabled",
                    "compat_plugin.disable" => "disabled",
                    "compat_plugin.reload" => "reloaded",
                    _ => "updated",
                };
                println!("{verb} {}", compat_list_line(result));
            } else {
                println!("{}", summary(method, result));
            }
        }
        "compat_plugin.remove" => {
            if result.get("removed").is_some() {
                println!("removed {}", text(&result["removed"]));
            } else {
                println!("{}", summary(method, result));
            }
        }
        "compat_marketplace.add" => {
            if let Some(mkt) = result.get("marketplace") {
                println!(
                    "added marketplace {}  format={}  items={}  source={}",
                    text(&mkt["name"]),
                    text(&mkt["format"]),
                    result["itemCount"].as_u64().unwrap_or(0),
                    text(&mkt["source"]),
                );
            } else {
                println!("{}", summary(method, result));
            }
        }
        "compat_marketplace.upgrade" => {
            let upgraded = result["upgraded"].as_array();
            if let Some(entries) = upgraded {
                for entry in entries {
                    println!(
                        "upgraded {}  items={}",
                        text(&entry["name"]),
                        entry["itemCount"].as_u64().unwrap_or(0),
                    );
                }
            } else {
                println!("{}", summary(method, result));
            }
        }
        "compat_marketplace.remove" => {
            println!("removed marketplace {}", text(&result["removed"]));
        }
        "compat_marketplace.list" => {
            for mkt in result["marketplaces"].as_array().into_iter().flatten() {
                println!(
                    "{}  format={}  items={}  source={}",
                    text(&mkt["name"]),
                    text(&mkt["format"]),
                    mkt["itemCount"].as_u64().unwrap_or(0),
                    text(&mkt["source"]),
                );
                if let Some(error) = mkt["error"].as_str() {
                    println!("    error: {}", safe(error));
                }
            }
        }
        "compat_marketplace.items" => {
            for item in result["items"].as_array().into_iter().flatten() {
                let mut detail = Vec::new();
                if let Some(category) = item["category"].as_str() {
                    detail.push(format!("[{}]", safe(category)));
                }
                if let Some(description) = item["description"].as_str() {
                    detail.push(safe(description).to_string());
                }
                let mut line = format!("{}@{}", text(&item["name"]), text(&item["marketplace"]));
                if !detail.is_empty() {
                    line.push_str("  ");
                    line.push_str(&detail.join(" "));
                }
                if item["installable"] == false {
                    line.push_str("  browse-only");
                }
                println!("{line}");
            }
        }
        "compat_marketplace.info" => {
            let item = result.get("item").unwrap_or(result);
            if item.get("name").is_some() && item.get("marketplace").is_some() {
                let mut line = format!("{}@{}", text(&item["name"]), text(&item["marketplace"]));
                if let Some(version) = item["version"].as_str() {
                    line.push_str(&format!("  v{}", safe(version)));
                }
                if let Some(category) = item["category"].as_str() {
                    line.push_str(&format!("  [{}]", safe(category)));
                }
                if item["installable"] == false {
                    line.push_str("  browse-only");
                }
                println!("{line}");
                if let Some(description) = item["description"].as_str() {
                    println!("  {}", safe(description));
                }
                if let Some(reason) = item["uninstallableReason"].as_str() {
                    println!("  reason: {}", safe(reason));
                }
            } else {
                println!("{}", summary(method, result));
            }
        }
        _ => println!("{}", summary(method, result)),
    }
}

fn compat_list_line(item: &Value) -> String {
    let mut parts = Vec::new();
    for key in ["skills", "mcp", "hooks", "bin"] {
        if item["components"][key] == true {
            parts.push(key);
        }
    }
    let state = if item["enabled"] == true {
        "enabled"
    } else {
        "disabled"
    };
    let origin = if item["readOnly"] == true {
        format!("{} (read-only)", text(&item["origin"]))
    } else {
        text(&item["origin"])
    };
    let mut line = format!(
        "{}  compat/{}  {}  {}  components={}",
        text(&item["name"]),
        text(&item["format"]),
        origin,
        state,
        if parts.is_empty() {
            "-".to_owned()
        } else {
            parts.join(",")
        },
    );
    if let Some(version) = item["version"].as_str() {
        line.push_str(&format!("  v{}", safe(version)));
    }
    for warning in item["warnings"].as_array().into_iter().flatten() {
        if let Some(text) = warning.as_str() {
            line.push_str(&format!("\n    warning: {}", safe(text)));
        }
    }
    for error in item["errors"].as_array().into_iter().flatten() {
        if let Some(text) = error.as_str() {
            line.push_str(&format!("\n    error: {}", safe(text)));
        }
    }
    line
}

async fn report_unrunnable_hooks(client: &mut Client, result: &Value) {
    let Some(id) = result["id"].as_str() else {
        return;
    };
    if !client.supports(&["hooks.catalog"]) {
        return;
    }
    let catalog = match read_catalog(client).await {
        Ok(catalog) => catalog,
        Err(error) => {
            eprintln!(
                "The installed plugin's hook handlers could not be checked: {}",
                safe_line(&error.to_string())
            );
            return;
        }
    };
    let source = format!("plugin:{id}");
    let mut lines = Vec::new();
    for entry in catalog["hooks"].as_array().into_iter().flatten() {
        if entry["source"].as_str() == Some(source.as_str())
            && entry["state"].as_str() != Some("ok")
        {
            lines.push(format!(
                "  {} {}",
                safe_line(entry["event"].as_str().unwrap_or("-")),
                safe_line(entry["state"].as_str().unwrap_or("-"))
            ));
        }
    }
    if !lines.is_empty() {
        println!("Hook handlers that will not run:");
        for line in lines {
            println!("{line}");
        }
        println!("See Hooks.md Appendix G for the events Dim runs and the differences.");
    }
}

async fn read_catalog(client: &mut Client) -> Result<Value> {
    let request = client.send("hooks.catalog", json!({})).await?;
    loop {
        match client.next().await? {
            Message::Response { id, result } if id == request => {
                return result.map_err(Into::into);
            }
            _ => {}
        }
    }
}

fn text(value: &Value) -> String {
    safe(value.as_str().unwrap_or("-")).to_string()
}

fn list_line(item: &Value) -> String {
    let mut line = format!("{}  use={}", text(&item["name"]), text(&item["use"]));
    let candidates: Vec<String> = item["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|candidate| text(&candidate["id"]))
        .collect();
    let installable = item["optional"] == true && candidates.is_empty();
    if installable {
        line.push_str("  optional, not installed");
    } else if let Some(status) = item["status"].as_str() {
        line.push_str(&format!("  {}", safe(status)));
    }
    if item["locked"] == true {
        line.push_str("  locked");
    }
    line.push_str(&format!("  candidates={}", candidates.join(",")));
    if let Some(error) = item["error"].as_str() {
        if let Some(code) = item["errorCode"].as_str() {
            line.push_str(&format!("\n    error: {} [{}]", safe(error), safe(code)));
        } else {
            line.push_str(&format!("\n    error: {}", safe(error)));
        }
    }
    if let Some(waiting) = item["waitingFor"].as_array().filter(|w| !w.is_empty()) {
        let names: Vec<String> = waiting.iter().map(text).collect();
        line.push_str(&format!("\n    waiting for: {}", names.join(", ")));
        for hint in plugin_dev::runtime_enable_hints(&item["waitingFor"]) {
            line.push_str(&format!("\n    enable runtime: {hint}"));
        }
    }
    if installable {
        line.push_str(&format!(
            "\n    install: dimcode plugin install --optional {}",
            text(&item["name"])
        ));
    }
    if let Some(version) = item["update"]["version"].as_str() {
        line.push_str(&format!("\n    update: {}", safe(version)));
    }
    if let Some(error) = item["update"]["error"].as_str() {
        line.push_str(&format!("\n    update failed: {}", safe(error)));
    }
    line
}

fn summary(method: &str, result: &Value) -> String {
    let action = method
        .trim_start_matches("compat_marketplace.")
        .trim_start_matches("compat_plugin.")
        .trim_start_matches("plugin.");
    let mut parts = vec![action.to_owned()];
    for (field, value) in result.as_object().into_iter().flatten() {
        let value = match value {
            Value::String(text) => safe(text).to_string(),
            other => safe(&other.to_string()).to_string(),
        };
        parts.push(format!("{field}={value}"));
    }
    if parts.len() == 1 {
        parts.push("done".into());
    }
    let mut output = parts.join(" ");
    if method == "plugin.install" {
        for hint in plugin_dev::runtime_enable_hints(&result["waitingFor"]) {
            output.push_str(&format!("\n    enable runtime: {hint}"));
        }
    }
    output
}

fn parse_inspect(rest: Vec<String>) -> std::result::Result<(String, Value), String> {
    let mut target = None;
    let mut json_output = false;
    let mut mode: Option<String> = None;
    let mut iter = rest.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--json" => json_output = true,
            "--native" if mode.is_none() => mode = Some("native".into()),
            "--compat" if mode.is_none() => mode = Some("compat".into()),
            "--format" if mode.is_none() => {
                let value = iter.next().ok_or(USAGE)?;
                if value != "native" && value != "compat" {
                    return Err("--format must be native or compat".into());
                }
                mode = Some(value);
            }
            value if value.starts_with("--") || target.is_some() => return Err(USAGE.into()),
            value => target = Some(value.to_owned()),
        }
    }
    let Some(target) = target else {
        return Err(USAGE.into());
    };
    let local_path = std::env::current_dir()
        .map_err(|error| error.to_string())?
        .join(&target);
    if let Some(error) = detect_metadata_subdir(&target, &local_path, "inspect") {
        return Err(error);
    }
    let explicit_path = target == "."
        || target == ".."
        || target.starts_with("./")
        || target.starts_with("../")
        || target.starts_with('/')
        || target.starts_with('\\')
        || target.contains('/')
        || target.contains('\\');
    let (has_native, has_compat) = if local_path.is_dir() {
        detect_local_format(&local_path)
    } else {
        (false, false)
    };
    let mut params = if explicit_path || has_native || has_compat {
        json!({
            "path": local_path,
            "displayTarget": target,
            "json": json_output,
        })
    } else {
        json!({
            "id": target,
            "json": json_output,
        })
    };
    if let Some(mode) = mode {
        params["__mode"] = json!(mode);
    }
    Ok(("plugin.inspect".into(), strip_nulls(params)))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectReport {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    root: Option<String>,
    installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    components: InspectComponents,
    warnings: Vec<InspectWarning>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    install_options: Option<InspectInstallOptions>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectComponents {
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<InspectCode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skills: Option<InspectSkills>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hooks: Option<InspectHooks>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp: Option<InspectMcp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ui: Option<InspectUi>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bin: Option<InspectBin>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectCode {
    state: String,
    entry: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime: Option<String>,
    isolated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectSkills {
    state: String,
    count: usize,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectHooks {
    state: String,
    handlers: usize,
    events: Vec<String>,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectMcp {
    state: String,
    inline: bool,
    source_file: String,
    servers: Vec<InspectMcpServer>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectMcpServer {
    name: String,
    transport: String,
    enabled: bool,
    source: String,
    source_file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectUi {
    state: String,
    panels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectBin {
    state: String,
    count: usize,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectWarning {
    code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectInstallOptions {
    no_enable: String,
    default: String,
}

const KNOWN_COMPAT_FIELDS: &[&str] = &[
    "$schema",
    "name",
    "version",
    "description",
    "author",
    "homepage",
    "repository",
    "license",
    "keywords",
    "interface",
    "skills",
    "hooks",
    "mcpServers",
    "lspServers",
    "statusLine",
    "commands",
    "agents",
    "outputStyles",
];

const KNOWN_NATIVE_FIELDS: &[&str] = &[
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

const UNMAPPED_COMPAT_COMPONENTS: &[(&str, &str)] = &[
    (
        "lspServers",
        "lspServers is not supported in compat manifests; bridge LSP via a runtime plugin",
    ),
    (
        "statusLine",
        "statusLine is not supported; use a session-panel UI extension instead",
    ),
    (
        "commands",
        "commands/ slash-command markdown files are ignored; expose workflows as skills/",
    ),
    (
        "agents",
        "agents is not supported in compat manifests; expose agent workflows via skills/",
    ),
    (
        "outputStyles",
        "outputStyles is not supported in compat manifests; expose styles via skills/",
    ),
];

async fn run_inspect(client: &mut Client, mut params: Value) -> Result<i32> {
    let json_output = params
        .as_object_mut()
        .and_then(|obj| obj.remove("json"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mode = params
        .as_object_mut()
        .and_then(|obj| obj.remove("__mode"))
        .and_then(|v| v.as_str().map(str::to_owned));

    let report = if let Some(path) = params["path"].as_str() {
        let display_target = params["displayTarget"].as_str();
        inspect_local_dir(Path::new(path), display_target, mode.as_deref())?
    } else if let Some(id) = params["id"].as_str() {
        inspect_installed(client, id, mode.as_deref()).await?
    } else {
        return Err(USAGE.into());
    };

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", format_inspect_report(&report));
    }
    Ok(0)
}

async fn inspect_installed(
    client: &mut Client,
    id: &str,
    mode: Option<&str>,
) -> Result<InspectReport> {
    if mode == Some("compat") {
        let result = call_compat(client, "compat_plugin.inspect", json!({"name": id})).await?;
        return Ok(inspect_from_compat_rpc(&result));
    }
    if mode == Some("native") {
        let native = send_rpc(client, "plugin.list", json!({})).await?;
        let (item, matched_candidate) = find_native_plugin(&native, id)
            .ok_or_else(|| format!("native plugin {:?} not found", safe(id)))?;
        return Ok(inspect_from_native_rpc(item, matched_candidate));
    }
    let native = send_rpc(client, "plugin.list", json!({})).await?;
    let native_match = find_native_plugin(&native, id);
    let compat_list = send_rpc(client, "compat_plugin.list", json!({})).await.ok();
    let in_compat = compat_list
        .as_ref()
        .is_some_and(|list| compat_owns(list, id));

    if native_match.is_some() && in_compat {
        return Err(format!(
            "plugin {:?} exists in both native and compat registries; pass --native or --compat",
            safe(id)
        )
        .into());
    }
    if in_compat {
        let result = call_compat(client, "compat_plugin.inspect", json!({"name": id})).await?;
        return Ok(inspect_from_compat_rpc(&result));
    }
    if let Some((item, matched_candidate)) = native_match {
        return Ok(inspect_from_native_rpc(item, matched_candidate));
    }
    Err(format!("plugin {:?} not found", safe(id)).into())
}

fn find_native_plugin<'a>(
    plugins: &'a Value,
    target: &str,
) -> Option<(&'a Value, Option<&'a Value>)> {
    let items = plugins.as_array()?;
    for item in items {
        if let Some(candidate) = item["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|candidate| candidate["id"].as_str() == Some(target))
        {
            return Some((item, Some(candidate)));
        }
    }
    items
        .iter()
        .find(|item| item["name"].as_str() == Some(target))
        .map(|item| (item, None))
}

fn inspect_from_compat_rpc(value: &Value) -> InspectReport {
    let enabled = value["enabled"].as_bool();
    let origin = if value["readOnly"] == true {
        value["origin"]
            .as_str()
            .map(|origin| format!("{origin} (read-only)"))
    } else {
        value["origin"].as_str().map(str::to_owned)
    };
    let mut report = if let Some(root) = value["root"].as_str()
        && let Ok(real_root) = std::fs::canonicalize(root)
        && let Ok(disk_report) =
            inspect_compat_dir(&real_root, None, true, enabled, origin.clone(), None)
    {
        disk_report
    } else {
        let state = if enabled == Some(false) {
            "disabled".to_owned()
        } else {
            "enabled".to_owned()
        };
        let format = value["format"]
            .as_str()
            .map(|fmt| format!("compat/{fmt}"))
            .unwrap_or_else(|| "compat".to_owned());
        InspectReport {
            name: value["name"].as_str().unwrap_or("-").to_owned(),
            version: value["version"].as_str().map(str::to_owned),
            format,
            root: value["root"].as_str().map(str::to_owned),
            installed: true,
            enabled,
            origin,
            description: value["description"].as_str().map(str::to_owned),
            components: InspectComponents {
                skills: (value["components"]["skills"] == true).then(|| InspectSkills {
                    state: state.clone(),
                    count: value["skills"].as_array().map_or(0, Vec::len),
                    path: "skills/".to_owned(),
                }),
                hooks: (value["components"]["hooks"] == true).then(|| InspectHooks {
                    state: state.clone(),
                    handlers: 0,
                    events: Vec::new(),
                    path: "hooks/hooks.json".to_owned(),
                }),
                mcp: (value["components"]["mcp"] == true).then(|| InspectMcp {
                    state: state.clone(),
                    inline: false,
                    source_file: ".mcp.json".to_owned(),
                    servers: Vec::new(),
                }),
                bin: (value["components"]["bin"] == true).then(|| InspectBin {
                    state,
                    count: 0,
                    path: "bin/".to_owned(),
                }),
                code: None,
                ui: None,
            },
            warnings: Vec::new(),
            errors: Vec::new(),
            install_options: None,
        }
    };
    for warning in value["warnings"].as_array().into_iter().flatten() {
        let Some(text) = warning.as_str() else {
            continue;
        };
        if text.starts_with("Unsupported component '") {
            continue;
        }
        if !report.warnings.iter().any(|item| item.message == text) {
            report.warnings.push(InspectWarning {
                code: "runtime_warning".into(),
                field: None,
                message: text.to_owned(),
            });
        }
    }
    for error in value["errors"].as_array().into_iter().flatten() {
        if let Some(text) = error.as_str() {
            report.errors.push(text.to_owned());
        }
    }
    report
}

fn inspect_from_native_rpc(item: &Value, matched_candidate: Option<&Value>) -> InspectReport {
    let name = item["name"].as_str().unwrap_or("-").to_owned();
    let active_use = item["use"].as_str();
    let candidate = matched_candidate
        .or_else(|| {
            item["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|candidate| active_use.is_some() && candidate["id"].as_str() == active_use)
        })
        .or_else(|| item["candidates"].as_array().and_then(|arr| arr.first()));
    let candidate_id = candidate.and_then(|c| c["id"].as_str());
    let is_active_candidate = match (candidate_id, active_use) {
        (Some(id), Some(active)) => id == active,
        (None, _) => true,
        (Some(_), None) => false,
    };
    let enabled = Some(item["off"] != true && is_active_candidate);
    let state = if enabled == Some(true) {
        "enabled".to_owned()
    } else {
        "disabled".to_owned()
    };
    let origin = candidate_id.or(active_use).map(str::to_owned);
    if let Some(path) = candidate.and_then(|c| c["source"]["path"].as_str())
        && let Ok(real_root) = std::fs::canonicalize(path)
        && let Ok(mut disk_report) = inspect_native_dir(&real_root, None, true, enabled, None)
    {
        disk_report.origin = origin;
        if let Some(error) = candidate.and_then(|c| c["error"].as_str()).or_else(|| {
            is_active_candidate
                .then(|| item["error"].as_str())
                .flatten()
        }) {
            disk_report.errors.push(error.to_owned());
        }
        return disk_report;
    }
    let kinds: Vec<&str> = candidate
        .and_then(|c| c["kinds"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut components = InspectComponents::default();
    if kinds.contains(&"code") {
        components.code = Some(InspectCode {
            state: state.clone(),
            entry: candidate_id.or(active_use).unwrap_or("builtin").to_owned(),
            runtime: None,
            isolated: false,
        });
    }
    if kinds.contains(&"skills") {
        components.skills = Some(InspectSkills {
            state: state.clone(),
            count: 0,
            path: "skills/".to_owned(),
        });
    }
    if kinds.contains(&"hooks") {
        components.hooks = Some(InspectHooks {
            state: state.clone(),
            handlers: 0,
            events: Vec::new(),
            path: "hooks.json".to_owned(),
        });
    }
    if kinds.contains(&"mcp") {
        components.mcp = Some(InspectMcp {
            state: state.clone(),
            inline: false,
            source_file: "mcp.json".to_owned(),
            servers: Vec::new(),
        });
    }
    if kinds.contains(&"ui") {
        components.ui = Some(InspectUi {
            state,
            panels: Vec::new(),
        });
    }
    let mut errors = Vec::new();
    if let Some(error) = candidate.and_then(|c| c["error"].as_str()).or_else(|| {
        is_active_candidate
            .then(|| item["error"].as_str())
            .flatten()
    }) {
        errors.push(error.to_owned());
    }
    InspectReport {
        name,
        version: None,
        format: "native".into(),
        root: None,
        installed: true,
        enabled,
        origin,
        description: None,
        components,
        warnings: Vec::new(),
        errors,
        install_options: None,
    }
}

fn inspect_local_dir(
    dir: &Path,
    display_target: Option<&str>,
    mode: Option<&str>,
) -> Result<InspectReport> {
    if !dir.is_dir() {
        let shown = display_target
            .map(str::to_owned)
            .unwrap_or_else(|| dir.display().to_string());
        return Err(format!("plugin directory not found: {}", safe(&shown)).into());
    }
    if let Some(target) = display_target
        && let Some(error) = detect_metadata_subdir(target, dir, "inspect")
    {
        return Err(error.into());
    }
    let real_root = std::fs::canonicalize(dir)?;
    let (has_native, has_compat) = detect_local_format(&real_root);
    if !has_native && !has_compat {
        return Err(
            "no dim-plugin.json, .codex-plugin/plugin.json, or .claude-plugin/plugin.json found in directory"
                .into(),
        );
    }
    if mode.is_none() && has_native && has_compat {
        return Err(
            "directory contains both dim-plugin.json and a Codex/Claude manifest; pass --format native or --format compat"
                .into(),
        );
    }
    let explicit_format = (has_native && has_compat).then_some(mode).flatten();
    match mode {
        Some("native") if !has_native => Err("no dim-plugin.json found in directory".into()),
        Some("compat") if !has_compat => Err(
            "no .codex-plugin/plugin.json or .claude-plugin/plugin.json found in directory".into(),
        ),
        Some("native") => {
            inspect_native_dir(&real_root, display_target, false, None, explicit_format)
        }
        Some("compat") => inspect_compat_dir(
            &real_root,
            display_target,
            false,
            None,
            None,
            explicit_format,
        ),
        _ if has_compat => inspect_compat_dir(&real_root, display_target, false, None, None, None),
        _ => inspect_native_dir(&real_root, display_target, false, None, None),
    }
}

fn warn_component(field: &str, message: impl Into<String>) -> InspectWarning {
    InspectWarning {
        code: "invalid_component".into(),
        field: Some(field.into()),
        message: message.into(),
    }
}

fn inspect_skills_component(
    real_root: &Path,
    rel: &str,
    state: &str,
    warnings: &mut Vec<InspectWarning>,
) -> Option<InspectSkills> {
    match resolve_inside_root(real_root, rel) {
        Ok(dir) if dir.is_dir() => Some(InspectSkills {
            state: state.to_owned(),
            count: count_skills_in_dir(&dir),
            path: ensure_trailing_slash(rel),
        }),
        Ok(_) => {
            warnings.push(warn_component(
                "skills",
                format!("declared skills path is not a directory: {rel}"),
            ));
            None
        }
        Err(message) => {
            warnings.push(warn_component("skills", message));
            None
        }
    }
}

fn inspect_hooks_component(
    real_root: &Path,
    rel: &str,
    explicit: bool,
    state: &str,
    warnings: &mut Vec<InspectWarning>,
) -> Option<InspectHooks> {
    match resolve_inside_root(real_root, rel) {
        Ok(file) if file.is_file() => match inspect_hooks_file(&file) {
            Ok((handlers, events)) => Some(InspectHooks {
                state: state.to_owned(),
                handlers,
                events,
                path: rel.to_owned(),
            }),
            Err(message) => {
                warnings.push(warn_component("hooks", message));
                None
            }
        },
        Ok(_) if explicit => {
            warnings.push(warn_component(
                "hooks",
                format!("declared hooks path is not a file: {rel}"),
            ));
            None
        }
        Ok(_) => None,
        Err(message) => {
            warnings.push(warn_component("hooks", message));
            None
        }
    }
}

fn inspect_mcp_file_component(
    real_root: &Path,
    rel: &str,
    field: &str,
    state: &str,
    warnings: &mut Vec<InspectWarning>,
) -> Option<InspectMcp> {
    match resolve_inside_root(real_root, rel) {
        Ok(file) if file.is_file() => {
            let (servers, mcp_warnings) = inspect_mcp_file(&file, rel, field, real_root);
            warnings.extend(mcp_warnings);
            (!servers.is_empty()).then(|| InspectMcp {
                state: effective_mcp_state(state, &servers),
                inline: false,
                source_file: rel.to_owned(),
                servers,
            })
        }
        Ok(_) => {
            warnings.push(warn_component(
                field,
                format!("declared {field} path is not a file: {rel}"),
            ));
            None
        }
        Err(message) => {
            warnings.push(warn_component(field, message));
            None
        }
    }
}

fn effective_mcp_state(bundle_state: &str, servers: &[InspectMcpServer]) -> String {
    if bundle_state == "disabled" || servers.iter().all(|server| !server.enabled) {
        "disabled".to_owned()
    } else {
        bundle_state.to_owned()
    }
}

fn format_cli_target(target: &str) -> String {
    if target.chars().any(|ch| {
        ch.is_whitespace()
            || matches!(
                ch,
                '\'' | '"' | '\\' | '$' | '`' | '&' | '|' | ';' | '(' | ')' | '<' | '>'
            )
    }) {
        format!("'{}'", target.replace('\'', "'\\''"))
    } else {
        target.to_owned()
    }
}

fn default_install_options(
    real_root: &Path,
    display_target: Option<&str>,
    installed: bool,
    explicit_format: Option<&str>,
) -> Option<InspectInstallOptions> {
    (!installed).then(|| {
        let raw_target = display_target
            .map(str::to_owned)
            .unwrap_or_else(|| real_root.display().to_string());
        let target = format_cli_target(&raw_target);
        let format_flag = explicit_format
            .map(|fmt| format!(" --format {fmt}"))
            .unwrap_or_default();
        InspectInstallOptions {
            no_enable: format!("dimcode plugin install {target}{format_flag} --no-enable"),
            default: format!("dimcode plugin install {target}{format_flag}"),
        }
    })
}

fn inspect_compat_dir(
    real_root: &Path,
    display_target: Option<&str>,
    installed: bool,
    enabled: Option<bool>,
    origin: Option<String>,
    explicit_format: Option<&str>,
) -> Result<InspectReport> {
    let (format, manifest_rel) = if real_root
        .join(".codex-plugin")
        .join("plugin.json")
        .is_file()
    {
        ("compat/codex", ".codex-plugin/plugin.json")
    } else {
        ("compat/claude", ".claude-plugin/plugin.json")
    };
    let manifest_path = resolve_inside_root(real_root, manifest_rel)
        .map_err(|message| format!("invalid manifest path: {message}"))?;
    let raw_text = std::fs::read_to_string(&manifest_path)?;
    let parsed: Value =
        serde_json::from_str(&raw_text).map_err(|error| format!("{manifest_rel}: {error}"))?;
    let manifest = parsed
        .as_object()
        .ok_or_else(|| format!("{manifest_rel} must be a JSON object"))?;
    let name = optional_non_empty_string(manifest, "name")?
        .ok_or_else(|| format!("{manifest_rel}: name must be a non-empty string"))?;
    let version = optional_non_empty_string(manifest, "version")?;
    let description = optional_non_empty_string(manifest, "description")?.or_else(|| {
        manifest
            .get("interface")
            .and_then(Value::as_object)
            .and_then(|iface| iface.get("shortDescription"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });

    let state = if enabled == Some(false) {
        "disabled"
    } else {
        "enabled"
    };
    let mut warnings = Vec::new();
    let mut components = InspectComponents::default();

    if let Some(rel) = optional_non_empty_string(manifest, "skills")? {
        components.skills = inspect_skills_component(real_root, &rel, state, &mut warnings);
    } else if real_root.join("skills").is_dir() {
        components.skills = inspect_skills_component(real_root, "skills", state, &mut warnings);
    }

    let hooks_candidate = if let Some(rel) = optional_non_empty_string(manifest, "hooks")? {
        Some((rel, true))
    } else if real_root.join("hooks").join("hooks.json").is_file() {
        Some(("hooks/hooks.json".to_owned(), false))
    } else if real_root.join("hooks.json").is_file() {
        Some(("hooks.json".to_owned(), false))
    } else {
        None
    };
    if let Some((rel, explicit)) = hooks_candidate {
        components.hooks = inspect_hooks_component(real_root, &rel, explicit, state, &mut warnings);
    }

    match manifest.get("mcpServers") {
        Some(Value::Object(inline_map)) => {
            let (servers, mcp_warnings) =
                inspect_mcp_server_map(inline_map, "inline", manifest_rel, real_root);
            warnings.extend(mcp_warnings);
            if !servers.is_empty() {
                components.mcp = Some(InspectMcp {
                    state: effective_mcp_state(state, &servers),
                    inline: true,
                    source_file: manifest_rel.to_owned(),
                    servers,
                });
            }
        }
        Some(Value::String(raw_rel)) if !raw_rel.trim().is_empty() => {
            components.mcp = inspect_mcp_file_component(
                real_root,
                raw_rel.trim(),
                "mcpServers",
                state,
                &mut warnings,
            );
        }
        None | Some(Value::Null) | Some(Value::String(_)) => {
            if real_root.join(".mcp.json").is_file() {
                components.mcp = inspect_mcp_file_component(
                    real_root,
                    ".mcp.json",
                    "mcpServers",
                    state,
                    &mut warnings,
                );
            }
        }
        Some(_) => {
            return Err(
                format!("{manifest_rel}: mcpServers must be a string or JSON object").into(),
            );
        }
    }

    if real_root.join("bin").is_dir() {
        match resolve_inside_root(real_root, "bin") {
            Ok(bin_dir) => {
                let count = count_files_in_dir(&bin_dir);
                if count > 0 {
                    components.bin = Some(InspectBin {
                        state: state.to_owned(),
                        count,
                        path: "bin/".to_owned(),
                    });
                }
            }
            Err(message) => warnings.push(warn_component("bin", message)),
        }
    }

    for (key, message) in UNMAPPED_COMPAT_COMPONENTS {
        let has_field = manifest.get(*key).is_some_and(|value| !value.is_null());
        if has_field || real_root.join(key).is_dir() {
            warnings.push(InspectWarning {
                code: "unmapped_field".into(),
                field: Some((*key).to_owned()),
                message: (*message).to_owned(),
            });
        }
    }
    for key in manifest.keys() {
        if !KNOWN_COMPAT_FIELDS.contains(&key.as_str()) {
            warnings.push(InspectWarning {
                code: "unmapped_field".into(),
                field: Some(key.clone()),
                message: format!("{key} is not supported in compat manifests and will be ignored"),
            });
        }
    }

    Ok(InspectReport {
        name,
        version,
        format: format.to_owned(),
        root: Some(real_root.display().to_string()),
        installed,
        enabled,
        origin,
        description,
        components,
        warnings,
        errors: Vec::new(),
        install_options: default_install_options(
            real_root,
            display_target,
            installed,
            explicit_format,
        ),
    })
}

fn inspect_native_dir(
    real_root: &Path,
    display_target: Option<&str>,
    installed: bool,
    enabled: Option<bool>,
    explicit_format: Option<&str>,
) -> Result<InspectReport> {
    let manifest_path = resolve_inside_root(real_root, "dim-plugin.json")
        .map_err(|message| format!("invalid manifest path: {message}"))?;
    let raw_text = std::fs::read_to_string(&manifest_path)?;
    let parsed: Value =
        serde_json::from_str(&raw_text).map_err(|error| format!("dim-plugin.json: {error}"))?;
    let manifest = parsed
        .as_object()
        .ok_or("dim-plugin.json must be a JSON object")?;
    let name = optional_non_empty_string(manifest, "name")?
        .ok_or("dim-plugin.json: name must be a non-empty string")?;
    let version = optional_non_empty_string(manifest, "version")?;
    let description = optional_non_empty_string(manifest, "description")?;

    let state = if enabled == Some(false) {
        "disabled"
    } else {
        "enabled"
    };
    let mut warnings = Vec::new();
    let mut components = InspectComponents::default();

    if let Some(code) = manifest.get("code").and_then(Value::as_object)
        && let Some(entry) = code.get("entry").and_then(Value::as_str)
    {
        let runtime = code
            .get("runtime")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let isolated = runtime.as_deref() == Some("binary")
            || code
                .get("isolated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        components.code = Some(InspectCode {
            state: state.to_owned(),
            entry: entry.to_owned(),
            runtime,
            isolated,
        });
    }
    if let Some(rel) = optional_non_empty_string(manifest, "skills")? {
        components.skills = inspect_skills_component(real_root, &rel, state, &mut warnings);
    }
    if let Some(rel) = optional_non_empty_string(manifest, "hooks")? {
        components.hooks = inspect_hooks_component(real_root, &rel, true, state, &mut warnings);
    }
    if let Some(rel) = optional_non_empty_string(manifest, "mcp")? {
        components.mcp = inspect_mcp_file_component(real_root, &rel, "mcp", state, &mut warnings);
    }
    if let Some(ui) = manifest.get("ui").and_then(Value::as_object) {
        let panels = ui
            .get("panels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|panel| panel.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect();
        components.ui = Some(InspectUi {
            state: state.to_owned(),
            panels,
        });
    }
    for key in manifest.keys() {
        if !KNOWN_NATIVE_FIELDS.contains(&key.as_str()) {
            warnings.push(InspectWarning {
                code: "unmapped_field".into(),
                field: Some(key.clone()),
                message: format!("{key} is not a recognized dim-plugin.json field"),
            });
        }
    }

    Ok(InspectReport {
        name,
        version,
        format: "native".to_owned(),
        root: Some(real_root.display().to_string()),
        installed,
        enabled,
        origin: None,
        description,
        components,
        warnings,
        errors: Vec::new(),
        install_options: default_install_options(
            real_root,
            display_target,
            installed,
            explicit_format,
        ),
    })
}

fn optional_non_empty_string(
    object: &Map<String, Value>,
    key: &str,
) -> std::result::Result<Option<String>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn ensure_trailing_slash(value: &str) -> String {
    let trimmed = value.trim_start_matches("./");
    if trimmed.ends_with('/') {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/")
    }
}

fn resolve_inside_root(real_root: &Path, relative: &str) -> std::result::Result<PathBuf, String> {
    let trimmed = relative.trim();
    if trimmed.is_empty() {
        return Err("path must not be empty".into());
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute() {
        return Err(format!("path must be relative to plugin root: {relative}"));
    }
    if rel_path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(format!("path escapes plugin root: {relative}"));
    }
    let joined = real_root.join(rel_path);
    let canonical =
        std::fs::canonicalize(&joined).map_err(|_| format!("path does not exist: {relative}"))?;
    if !canonical.starts_with(real_root) {
        return Err(format!("symlink escapes plugin root: {relative}"));
    }
    Ok(canonical)
}

fn count_skills_in_dir(root: &Path) -> usize {
    let mut visited = BTreeSet::new();
    count_skills_walk(root, root, 0, &mut visited)
}

fn count_skills_walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    visited: &mut BTreeSet<PathBuf>,
) -> usize {
    if depth > 10 {
        return 0;
    }
    let Ok(real) = std::fs::canonicalize(dir) else {
        return 0;
    };
    if !real.starts_with(root) || !visited.insert(real) {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && entry.file_name() == "SKILL.md" {
            count += 1;
        } else if path.is_dir() {
            count += count_skills_walk(root, &path, depth + 1, visited);
        }
    }
    count
}

fn count_files_in_dir(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .count()
}

fn inspect_hooks_file(file: &Path) -> std::result::Result<(usize, Vec<String>), String> {
    let raw_text = std::fs::read_to_string(file).map_err(|error| error.to_string())?;
    let parsed: Value = serde_json::from_str(&raw_text)
        .map_err(|error| format!("invalid hooks config: {error}"))?;
    let hooks = parsed
        .get("hooks")
        .and_then(Value::as_object)
        .ok_or("invalid hooks config: expected { hooks: { ... } }")?;
    let mut total_handlers = 0;
    let mut events = Vec::new();
    for (event_name, raw_groups) in hooks {
        let Some(groups) = raw_groups.as_array() else {
            continue;
        };
        let mut event_handlers = 0;
        for group in groups {
            let Some(handlers) = group.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for handler in handlers {
                let Some(obj) = handler.as_object() else {
                    continue;
                };
                if obj.get("type").and_then(Value::as_str).is_some()
                    || obj.get("command").and_then(Value::as_str).is_some()
                {
                    event_handlers += 1;
                }
            }
        }
        if event_handlers > 0 {
            total_handlers += event_handlers;
            events.push(event_name.clone());
        }
    }
    Ok((total_handlers, events))
}

fn substitute_plugin_root_vars(text: &str, bundle_root: &str) -> String {
    text.replace("${CLAUDE_PLUGIN_ROOT}", bundle_root)
        .replace("${CODEX_PLUGIN_ROOT}", bundle_root)
        .replace("${PLUGIN_ROOT}", bundle_root)
}

fn inspect_mcp_file(
    file: &Path,
    source_file: &str,
    field: &str,
    real_root: &Path,
) -> (Vec<InspectMcpServer>, Vec<InspectWarning>) {
    let raw_text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) => {
            return (
                Vec::new(),
                vec![warn_component(
                    field,
                    format!("cannot read MCP config {source_file}: {error}"),
                )],
            );
        }
    };
    let parsed: Value = match serde_json::from_str(&raw_text) {
        Ok(value) => value,
        Err(error) => {
            return (
                Vec::new(),
                vec![warn_component(
                    field,
                    format!("invalid MCP config {source_file}: {error}"),
                )],
            );
        }
    };
    let Some(root_obj) = parsed.as_object() else {
        return (
            Vec::new(),
            vec![warn_component(
                field,
                format!("invalid MCP config {source_file}: root must be a JSON object"),
            )],
        );
    };
    let servers_map = if let Some(inner) = root_obj.get("mcpServers") {
        inner.as_object()
    } else if !root_obj.is_empty() && root_obj.values().all(Value::is_object) {
        Some(root_obj)
    } else {
        None
    };
    let Some(servers_map) = servers_map else {
        return (
            Vec::new(),
            vec![warn_component(
                field,
                format!("invalid MCP config {source_file}: missing mcpServers object"),
            )],
        );
    };
    inspect_mcp_server_map(servers_map, "file", source_file, real_root)
}

fn validate_string_map(value: Option<&Value>, label: &str) -> std::result::Result<(), String> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let Some(map) = value.as_object() else {
        return Err(format!("{label} must be an object of strings"));
    };
    for (key, entry) in map {
        if !entry.is_string() {
            return Err(format!("{label}.{key} must be a string"));
        }
    }
    Ok(())
}

fn is_absolute_http_url(raw: &str) -> bool {
    url::Url::parse(raw).is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https"))
}

fn validate_mcp_timeout(obj: &Map<String, Value>) -> std::result::Result<(), String> {
    let raw = obj
        .get("timeout")
        .filter(|v| !v.is_null())
        .or_else(|| obj.get("timeoutMs").filter(|v| !v.is_null()));
    let Some(raw) = raw else {
        return Ok(());
    };
    let Some(number) = raw.as_f64().filter(|n| n.is_finite()) else {
        return Err("timeout must be a finite number".into());
    };
    let ms = number.round();
    if !(1_000.0..=86_400_000.0).contains(&ms) {
        return Err("timeout must be between 1000 and 86400000 ms".into());
    }
    Ok(())
}

fn inspect_mcp_server_map(
    servers_map: &Map<String, Value>,
    source: &str,
    source_file: &str,
    real_root: &Path,
) -> (Vec<InspectMcpServer>, Vec<InspectWarning>) {
    let bundle_root = real_root.to_string_lossy();
    let mut servers = Vec::new();
    let mut warnings = Vec::new();
    for (id, entry) in servers_map {
        if id.trim().is_empty() {
            warnings.push(warn_component(
                "mcpServers",
                "skipped MCP server with empty id",
            ));
            continue;
        }
        let Some(obj) = entry.as_object() else {
            warnings.push(warn_component(
                "mcpServers",
                format!("MCP server {id}: expected JSON object"),
            ));
            continue;
        };
        if obj.contains_key("$generation") {
            warnings.push(warn_component(
                "mcpServers",
                format!("MCP server {id}: reserved field $generation is not allowed"),
            ));
            continue;
        }
        if let Some(oauth_resource) = obj.get("oauth_resource").filter(|v| !v.is_null())
            && !oauth_resource.as_str().is_some_and(is_absolute_http_url)
        {
            warnings.push(warn_component(
                "mcpServers",
                format!("MCP server {id}: oauth_resource must be an absolute http(s) URL"),
            ));
            continue;
        }
        let has_headers = obj.get("headers").is_some_and(|v| !v.is_null());
        let has_http_headers = obj.get("http_headers").is_some_and(|v| !v.is_null());
        if has_headers && has_http_headers {
            warnings.push(warn_component(
                "mcpServers",
                format!("MCP server {id}: cannot specify both headers and http_headers"),
            ));
            continue;
        }
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|cmd| substitute_plugin_root_vars(cmd, &bundle_root));
        let url = obj
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let transport = match obj.get("type") {
            Some(Value::String(raw_type)) => match raw_type.as_str() {
                "stdio" => "stdio",
                "http" | "streamable-http" => "http",
                "sse" => "sse",
                other => {
                    warnings.push(warn_component(
                        "mcpServers",
                        format!("MCP server {id}: unsupported transport type {other:?}"),
                    ));
                    continue;
                }
            },
            None | Some(Value::Null) if command.is_some() => "stdio",
            None | Some(Value::Null) if url.is_some() => "http",
            None | Some(Value::Null) => {
                warnings.push(warn_component(
                    "mcpServers",
                    format!("MCP server {id}: missing type, command, or url"),
                ));
                continue;
            }
            Some(_) => {
                warnings.push(warn_component(
                    "mcpServers",
                    format!("MCP server {id}: type must be a string"),
                ));
                continue;
            }
        };
        let enabled = match obj.get("enabled") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => {
                warnings.push(warn_component(
                    "mcpServers",
                    format!("MCP server {id}: enabled must be a boolean"),
                ));
                continue;
            }
        };
        if let Err(error) = validate_mcp_timeout(obj) {
            warnings.push(warn_component(
                "mcpServers",
                format!("MCP server {id}: {error}"),
            ));
            continue;
        }
        let mut args = Vec::new();
        if transport == "stdio" {
            if command.is_none() {
                warnings.push(warn_component(
                    "mcpServers",
                    format!("MCP server {id}: stdio server requires a non-empty command"),
                ));
                continue;
            }
            if let Some(raw_args) = obj.get("args").filter(|v| !v.is_null()) {
                let Some(items) = raw_args.as_array() else {
                    warnings.push(warn_component(
                        "mcpServers",
                        format!("MCP server {id}: args must be an array of strings"),
                    ));
                    continue;
                };
                if !items.iter().all(Value::is_string) {
                    warnings.push(warn_component(
                        "mcpServers",
                        format!("MCP server {id}: args must be an array of strings"),
                    ));
                    continue;
                }
                args = items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|arg| substitute_plugin_root_vars(arg, &bundle_root))
                    .collect();
            }
            if let Err(error) = validate_string_map(obj.get("env"), "env") {
                warnings.push(warn_component(
                    "mcpServers",
                    format!("MCP server {id}: {error}"),
                ));
                continue;
            }
            if let Some(raw_cwd) = obj.get("cwd").filter(|v| !v.is_null()) {
                let Some(cwd_text) = raw_cwd.as_str().map(str::trim).filter(|s| !s.is_empty())
                else {
                    warnings.push(warn_component(
                        "mcpServers",
                        format!("MCP server {id}: cwd must be a non-empty string"),
                    ));
                    continue;
                };
                let substituted = substitute_plugin_root_vars(cwd_text, &bundle_root);
                let candidate = if Path::new(&substituted).is_absolute() {
                    PathBuf::from(&substituted)
                } else {
                    real_root.join(&substituted)
                };
                if !candidate.is_dir() {
                    warnings.push(warn_component(
                        "mcpServers",
                        format!("MCP server {id}: cwd directory does not exist: {cwd_text}"),
                    ));
                    continue;
                }
                match std::fs::canonicalize(&candidate) {
                    Ok(real_cwd) if real_cwd.starts_with(real_root) => {}
                    _ => {
                        warnings.push(warn_component(
                            "mcpServers",
                            format!("MCP server {id}: cwd escapes plugin directory: {cwd_text}"),
                        ));
                        continue;
                    }
                }
            }
        } else {
            if url.is_none() {
                warnings.push(warn_component(
                    "mcpServers",
                    format!("MCP server {id}: remote server requires a non-empty url"),
                ));
                continue;
            }
            let headers_val = if has_http_headers {
                obj.get("http_headers")
            } else {
                obj.get("headers")
            };
            if let Err(error) = validate_string_map(headers_val, "headers") {
                warnings.push(warn_component(
                    "mcpServers",
                    format!("MCP server {id}: {error}"),
                ));
                continue;
            }
            if let Some(oauth) = obj.get("oauth").filter(|v| !v.is_null())
                && !oauth.is_object()
            {
                warnings.push(warn_component(
                    "mcpServers",
                    format!("MCP server {id}: oauth must be an object"),
                ));
                continue;
            }
        }
        servers.push(InspectMcpServer {
            name: id.clone(),
            transport: transport.to_owned(),
            enabled,
            source: source.to_owned(),
            source_file: source_file.to_owned(),
            command: if transport == "stdio" { command } else { None },
            args,
            url: if transport == "stdio" { None } else { url },
        });
    }
    (servers, warnings)
}

fn format_inspect_report(report: &InspectReport) -> String {
    let mut lines = Vec::new();
    let version_suffix = report
        .version
        .as_deref()
        .map(|version| format!(" v{}", safe(version)))
        .unwrap_or_default();
    lines.push(format!(
        "Package: {}{} (format: {})",
        safe(&report.name),
        version_suffix,
        safe(&report.format),
    ));
    if let Some(root) = &report.root {
        lines.push(format!("Root:    {}", safe(root)));
    }
    if report.installed {
        let state = match report.enabled {
            Some(true) => "enabled",
            Some(false) => "disabled",
            None => "installed",
        };
        if let Some(origin) = &report.origin {
            lines.push(format!("Status:  {state} ({})", safe(origin)));
        } else {
            lines.push(format!("Status:  {state}"));
        }
    }

    let mut component_lines = Vec::new();
    if let Some(code) = &report.components.code {
        let mode = if code.runtime.as_deref() == Some("binary") {
            "binary"
        } else if code.isolated {
            "isolated"
        } else {
            "in-process"
        };
        component_lines.push(format!(
            "  code     {:<8}  {} ({mode})",
            safe(&code.state),
            safe(&code.entry),
        ));
    }
    if let Some(skills) = &report.components.skills {
        let noun = if skills.count == 1 { "skill" } else { "skills" };
        component_lines.push(format!(
            "  skills   {:<8}  {} {noun} ({})",
            safe(&skills.state),
            skills.count,
            safe(&skills.path),
        ));
    }
    if let Some(hooks) = &report.components.hooks {
        let noun = if hooks.handlers == 1 {
            "handler"
        } else {
            "handlers"
        };
        let events = if hooks.events.is_empty() {
            String::new()
        } else {
            format!(
                " ({})",
                hooks
                    .events
                    .iter()
                    .map(|event| safe(event))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        component_lines.push(format!(
            "  hooks    {:<8}  {} {noun}{events}",
            safe(&hooks.state),
            hooks.handlers,
        ));
    }
    if let Some(mcp) = &report.components.mcp {
        let active_servers: Vec<&InspectMcpServer> =
            mcp.servers.iter().filter(|server| server.enabled).collect();
        let disabled_servers: Vec<&InspectMcpServer> = mcp
            .servers
            .iter()
            .filter(|server| !server.enabled)
            .collect();
        let format_server_target = |server: &InspectMcpServer| -> String {
            if let Some(command) = &server.command {
                if server.args.is_empty() {
                    safe(command)
                } else {
                    let args = server
                        .args
                        .iter()
                        .map(|arg| safe(arg))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("{} {args}", safe(command))
                }
            } else if let Some(url) = &server.url {
                safe(url)
            } else {
                "-".to_owned()
            }
        };
        if !active_servers.is_empty() || disabled_servers.is_empty() {
            let count = active_servers.len();
            let kind_label = if mcp.inline {
                if count == 1 {
                    "inline server"
                } else {
                    "inline servers"
                }
            } else if count == 1 {
                "server"
            } else {
                "servers"
            };
            let names = active_servers
                .iter()
                .map(|server| format!("{:?}", safe(&server.name)))
                .collect::<Vec<_>>()
                .join(", ");
            let detail = if names.is_empty() {
                format!("from {}", safe(&mcp.source_file))
            } else {
                format!("{names} from {}", safe(&mcp.source_file))
            };
            component_lines.push(format!(
                "  mcp      {:<8}  {count} {kind_label} ({detail})",
                safe(&mcp.state),
            ));
            for server in &active_servers {
                component_lines.push(format!(
                    "                     - {} [{}]: {}",
                    safe(&server.name),
                    safe(&server.transport),
                    format_server_target(server),
                ));
            }
        }
        if !disabled_servers.is_empty() {
            let count = disabled_servers.len();
            let kind_label = if mcp.inline {
                if count == 1 {
                    "inline server"
                } else {
                    "inline servers"
                }
            } else if count == 1 {
                "server"
            } else {
                "servers"
            };
            let names = disabled_servers
                .iter()
                .map(|server| format!("{:?}", safe(&server.name)))
                .collect::<Vec<_>>()
                .join(", ");
            component_lines.push(format!(
                "  mcp      disabled  {count} {kind_label} ({names} from {})",
                safe(&mcp.source_file),
            ));
            for server in &disabled_servers {
                component_lines.push(format!(
                    "                     - {} [{}, disabled]: {}",
                    safe(&server.name),
                    safe(&server.transport),
                    format_server_target(server),
                ));
            }
        }
    }
    if let Some(ui) = &report.components.ui {
        let noun = if ui.panels.len() == 1 {
            "panel"
        } else {
            "panels"
        };
        let ids = if ui.panels.is_empty() {
            String::new()
        } else {
            format!(
                " ({})",
                ui.panels
                    .iter()
                    .map(|id| safe(id))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        component_lines.push(format!(
            "  ui       {:<8}  {} {noun}{ids}",
            safe(&ui.state),
            ui.panels.len(),
        ));
    }
    if let Some(bin) = &report.components.bin {
        let noun = if bin.count == 1 {
            "executable"
        } else {
            "executables"
        };
        component_lines.push(format!(
            "  bin      {:<8}  {} {noun} ({})",
            safe(&bin.state),
            bin.count,
            safe(&bin.path),
        ));
    }

    let heading = if report.format.starts_with("compat/") {
        "Translated components:"
    } else {
        "Components:"
    };
    lines.push(String::new());
    lines.push(heading.to_owned());
    if component_lines.is_empty() {
        lines.push("  (none)".to_owned());
    } else {
        lines.extend(component_lines);
    }

    let unmapped: Vec<&InspectWarning> = report
        .warnings
        .iter()
        .filter(|warning| warning.code == "unmapped_field")
        .collect();
    let other_warnings: Vec<&InspectWarning> = report
        .warnings
        .iter()
        .filter(|warning| warning.code != "unmapped_field")
        .collect();

    if !unmapped.is_empty() {
        lines.push(String::new());
        lines.push("Unmapped fields (ignored by Dim):".to_owned());
        for warning in unmapped {
            lines.push(format!(
                "  WARN [{}] {}",
                safe(&warning.code),
                safe_line(&warning.message),
            ));
        }
    }
    if !other_warnings.is_empty() {
        lines.push(String::new());
        lines.push("Warnings:".to_owned());
        for warning in other_warnings {
            lines.push(format!(
                "  WARN [{}] {}",
                safe(&warning.code),
                safe_line(&warning.message),
            ));
        }
    }
    if !report.errors.is_empty() {
        lines.push(String::new());
        lines.push("Errors:".to_owned());
        for error in &report.errors {
            lines.push(format!("  ERROR {}", safe_line(error)));
        }
    }

    if let Some(options) = &report.install_options {
        let width = options.no_enable.len().max(options.default.len()) + 3;
        lines.push(String::new());
        lines.push("Install options:".to_owned());
        lines.push(format!(
            "  {:<width$}(install without starting MCP servers yet)",
            safe(&options.no_enable),
        ));
        lines.push(format!(
            "  {:<width$}(install and enable immediately)",
            safe(&options.default),
        ));
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::{format_inspect_report, inspect_local_dir, list_line, parse};
    use serde_json::{Value, json};

    fn parsed(args: &[&str]) -> Result<(String, Value), String> {
        parse(&mut args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn panel_changes_call_their_plugin_methods() {
        use super::call;
        use crate::model::session::PluginAction;
        let cases = [
            (
                PluginAction::Enable("web".into()),
                "plugin.enable",
                json!({"name": "web"}),
            ),
            (
                PluginAction::Disable("web".into()),
                "plugin.disable",
                json!({"name": "web"}),
            ),
            (
                PluginAction::Reload("web".into()),
                "plugin.reload",
                json!({"name": "web"}),
            ),
            (
                PluginAction::Install("/p/my-tool".into()),
                "plugin.install",
                json!({"source": {"path": "/p/my-tool"}}),
            ),
            (
                PluginAction::InstallOptional("light-ocr".into()),
                "plugin.install",
                json!({"source": {"optional": "light-ocr"}}),
            ),
        ];
        for (action, method, params) in cases {
            assert_eq!(call(&action), (method, params), "{action:?}");
        }
    }

    #[test]
    fn usage_forms_map_to_plugin_methods() {
        let cwd = std::env::current_dir().unwrap();
        let cases = [
            (vec!["list"], "plugin.list", json!({})),
            (
                vec!["install", "x", "--no-enable", "--id", "y"],
                "plugin.install",
                json!({"source": {"path": cwd.join("x")}, "enable": false, "id": "y"}),
            ),
            (
                vec!["install", "https://h/r.git", "--ref", "v1"],
                "plugin.install",
                json!({"source": {"git": "https://h/r.git", "ref": "v1"}, "enable": true}),
            ),
            (
                vec!["install", "file:///r.git"],
                "plugin.install",
                json!({"source": {"git": "file:///r.git"}, "enable": true}),
            ),
            (
                vec!["install", "--optional", "light-ocr"],
                "plugin.install",
                json!({"source": {"optional": "light-ocr"}, "enable": true}),
            ),
            (
                vec![
                    "install",
                    "--optional",
                    "light-ocr",
                    "--id",
                    "ocr",
                    "--no-enable",
                ],
                "plugin.install",
                json!({"source": {"optional": "light-ocr"}, "enable": false, "id": "ocr"}),
            ),
            (vec!["enable", "n"], "plugin.enable", json!({"name": "n"})),
            (
                vec!["enable", "n", "--use", "builtin"],
                "plugin.enable",
                json!({"name": "n", "use": "builtin"}),
            ),
            (vec!["disable", "n"], "plugin.disable", json!({"name": "n"})),
            (vec!["reload", "n"], "plugin.reload", json!({"name": "n"})),
            (vec!["update", "i"], "plugin.update", json!({"id": "i"})),
            (vec!["remove", "i"], "plugin.remove", json!({"id": "i"})),
        ];
        for (args, method, params) in cases {
            assert_eq!(parsed(&args), Ok((method.to_owned(), params)), "{args:?}");
        }
        for args in [
            vec!["list", "x"],
            vec!["install"],
            vec!["install", "x", "--ref", "v1"],
            vec!["install", "--optional", "light-ocr", "--ref", "v1"],
            vec!["install", "x", "--optional", "light-ocr"],
            vec!["install", "--optional"],
            vec!["enable", "n", "--use"],
            vec!["remove"],
            vec!["frobnicate"],
        ] {
            assert!(parsed(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn compat_and_marketplace_forms_auto_dispatch() {
        assert_eq!(
            parsed(&["install", "kit@acme", "--skill", "a", "--overwrite"]),
            Ok((
                "compat_marketplace.install".to_owned(),
                json!({"target": "kit@acme", "skills": ["a"], "overwrite": true, "enable": true})
            ))
        );
        assert_eq!(
            parsed(&["install", "owner/repo", "--ref", "v2"]),
            Ok((
                "compat_plugin.install".to_owned(),
                json!({"source": "owner/repo", "ref": "v2", "overwrite": false, "enable": true})
            ))
        );
        assert_eq!(
            parsed(&["marketplace", "add", "owner/market", "--name", "acme"]),
            Ok((
                "compat_marketplace.add".to_owned(),
                json!({"source": "owner/market", "name": "acme"})
            ))
        );
        assert_eq!(
            parsed(&["marketplace", "items", "acme", "--query", "sql"]),
            Ok((
                "compat_marketplace.items".to_owned(),
                json!({"marketplace": "acme", "query": "sql"})
            ))
        );
        assert_eq!(
            parsed(&["check-update", "kit"]),
            Ok((
                "compat_plugin.check_update".to_owned(),
                json!({"name": "kit"})
            ))
        );
        assert_eq!(
            parsed(&["disable", "kit", "--compat"]),
            Ok(("compat_plugin.disable".to_owned(), json!({"name": "kit"})))
        );
    }

    #[test]
    fn local_codex_directory_routes_to_compat_install() {
        let dir = std::env::temp_dir().join(format!("dim-cli-compat-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".codex-plugin")).unwrap();
        std::fs::write(
            dir.join(".codex-plugin/plugin.json"),
            r#"{"name":"sample-kit"}"#,
        )
        .unwrap();
        let target = dir.to_string_lossy().into_owned();
        let result = parsed(&["install", &target]);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            result,
            Ok((
                "compat_plugin.install".to_owned(),
                json!({"source": dir, "enable": true, "overwrite": false})
            ))
        );
    }

    #[test]
    fn an_uninstalled_optional_item_shows_its_install_command() {
        let item = json!({
            "name": "light-ocr",
            "use": null,
            "off": true,
            "locked": false,
            "candidates": [],
            "optional": true,
        });
        let line = list_line(&item);
        assert!(line.contains("light-ocr"), "{line}");
        assert!(line.contains("not installed"), "{line}");
        assert!(
            line.contains("dimcode plugin install --optional light-ocr"),
            "{line}"
        );
        let plain = json!({
            "name": "web",
            "use": "web",
            "status": "running",
            "locked": true,
            "candidates": [{"id": "web"}],
            "error": "last start failed",
            "waitingFor": ["node"],
        });
        let line = list_line(&plain);
        assert!(
            line.starts_with("web  use=web  running  locked  candidates=web\n"),
            "{line}"
        );
        assert!(line.contains("\n    error: last start failed"), "{line}");
        assert!(line.contains("\n    waiting for: node"), "{line}");
        assert!(!line.contains("optional"), "{line}");
        assert!(!line.contains("update"), "{line}");
    }

    #[test]
    fn an_installed_item_with_an_update_shows_its_version() {
        let item = json!({
            "name": "light-ocr",
            "use": "light-ocr",
            "status": "running",
            "locked": false,
            "candidates": [{"id": "light-ocr"}],
            "optional": true,
            "update": {"version": "1.1.0"},
        });
        let line = list_line(&item);
        assert!(line.contains("light-ocr"), "{line}");
        assert!(line.contains("1.1.0"), "the version is named: {line}");
        assert!(
            !line.contains("update failed"),
            "no failure is invented: {line}"
        );
    }

    #[test]
    fn a_failed_update_shows_both_lines() {
        let item = json!({
            "name": "light-ocr",
            "use": "light-ocr",
            "status": "running",
            "locked": false,
            "candidates": [{"id": "light-ocr"}],
            "update": {"version": "1.1.0", "error": "network unreachable"},
        });
        let line = list_line(&item);
        assert!(line.contains("1.1.0"), "the version is named: {line}");
        assert!(
            line.contains("network unreachable"),
            "the failure is named: {line}"
        );
    }

    #[test]
    fn native_install_supports_overwrite_with_id_and_replace_slot() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            parsed(&["install", "x", "--id", "my-id", "--overwrite"]),
            Ok((
                "plugin.install".to_owned(),
                json!({
                    "source": {"path": cwd.join("x")},
                    "enable": true,
                    "id": "my-id",
                    "overwrite": true,
                })
            ))
        );
        assert_eq!(
            parsed(&["install", "x", "--replace", "AutoReview"]),
            Ok((
                "plugin.install".to_owned(),
                json!({
                    "source": {"path": cwd.join("x")},
                    "enable": true,
                    "replace": "AutoReview",
                })
            ))
        );
        assert!(
            parsed(&[
                "install",
                "x",
                "--format",
                "compat",
                "--replace",
                "AutoReview"
            ])
            .is_err()
        );
        assert_eq!(
            parsed(&["slots", "--json"]),
            Ok(("plugin.slots".to_owned(), json!({"__json": true})))
        );
        assert_eq!(
            parsed(&["check", "./demo", "--json"]),
            Ok((
                "plugin.check".to_owned(),
                json!({"dir": "./demo", "__json": true})
            ))
        );
        assert_eq!(
            parsed(&[
                "init",
                "./demo",
                "--template",
                "slot",
                "--slot",
                "AutoReview"
            ]),
            Ok((
                "plugin.init".to_owned(),
                json!({
                    "dir": "./demo",
                    "template": "slot",
                    "slot": "AutoReview",
                    "force": false,
                })
            ))
        );
    }

    #[test]
    fn list_line_and_install_summary_render_error_codes_and_runtime_hints() {
        let failed = json!({
            "name": "AutoReview",
            "use": "my-autoreview",
            "status": "failed",
            "candidates": [{"id": "builtin"}, {"id": "my-autoreview"}],
            "error": "Plugin method names must use lowercase snake_case",
            "errorCode": "invalid_method_name",
        });
        let line = list_line(&failed);
        assert!(
            line.contains(
                "\n    error: Plugin method names must use lowercase snake_case [invalid_method_name]"
            ),
            "{line}"
        );

        let pending = json!({
            "name": "AutoReview",
            "use": "my-autoreview",
            "status": "pending",
            "candidates": [{"id": "builtin"}, {"id": "my-autoreview"}],
            "waitingFor": ["session-node"],
        });
        let line = list_line(&pending);
        assert!(line.contains("\n    waiting for: session-node"), "{line}");
        assert!(
            line.contains("\n    enable runtime: dimcode runtime install node"),
            "{line}"
        );

        let install = super::summary(
            "plugin.install",
            &json!({
                "status": "pending",
                "id": "my-autoreview",
                "name": "AutoReview",
                "waitingFor": ["session-node"],
            }),
        );
        assert!(
            install.contains("\n    enable runtime: dimcode runtime install node"),
            "{install}"
        );

        let py_install = super::summary(
            "plugin.install",
            &json!({
                "status": "pending",
                "id": "py-tool",
                "name": "py-tool",
                "waitingFor": ["pythonRuntime"],
            }),
        );
        assert!(
            py_install.contains("\n    enable runtime: dimcode runtime install python"),
            "{py_install}"
        );
    }

    #[test]
    fn metadata_subdir_install_and_inspect_return_actionable_root_error() {
        let root = std::env::temp_dir().join(format!("dim-cli-subdir-{}", uuid::Uuid::new_v4()));
        let claude_dir = root.join(".claude-plugin");
        let codex_dir = root.join(".codex-plugin");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(claude_dir.join("plugin.json"), r#"{"name":"ts-stack"}"#).unwrap();
        std::fs::write(codex_dir.join("plugin.json"), r#"{"name":"ts-stack"}"#).unwrap();

        let root_str = root.to_string_lossy().into_owned();
        let claude_str = claude_dir.to_string_lossy().into_owned();
        let claude_trailing = format!("{claude_str}/");
        let codex_str = codex_dir.to_string_lossy().into_owned();

        let install_claude = parsed(&["install", &claude_str]).unwrap_err();
        assert_eq!(
            install_claude,
            format!(
                "{claude_str:?} is a plugin metadata subdirectory; pass the package root instead:\n  dimcode plugin install {root_str}"
            )
        );
        let install_trailing = parsed(&["install", &claude_trailing]).unwrap_err();
        assert_eq!(install_trailing, install_claude);

        let install_codex = parsed(&["install", &codex_str]).unwrap_err();
        assert_eq!(
            install_codex,
            format!(
                "{codex_str:?} is a plugin metadata subdirectory; pass the package root instead:\n  dimcode plugin install {root_str}"
            )
        );

        let inspect_claude = parsed(&["inspect", &claude_str]).unwrap_err();
        assert_eq!(
            inspect_claude,
            format!(
                "{claude_str:?} is a plugin metadata subdirectory; pass the package root instead:\n  dimcode plugin inspect {root_str}"
            )
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn inspect_cli_parse_dispatches_paths_ids_and_json_flag() {
        let dir = std::env::temp_dir().join(format!("dim-cli-inspect-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::write(
            dir.join(".claude-plugin/plugin.json"),
            r#"{"name":"sample-kit"}"#,
        )
        .unwrap();
        let target = dir.to_string_lossy().into_owned();

        assert_eq!(
            parsed(&["inspect", &target]),
            Ok((
                "plugin.inspect".to_owned(),
                json!({"path": dir, "displayTarget": target, "json": false})
            ))
        );
        assert_eq!(
            parsed(&["inspect", &target, "--json"]),
            Ok((
                "plugin.inspect".to_owned(),
                json!({"path": dir, "displayTarget": target, "json": true})
            ))
        );
        assert_eq!(
            parsed(&["inspect", "--json", "ts-stack", "--compat"]),
            Ok((
                "plugin.inspect".to_owned(),
                json!({"id": "ts-stack", "json": true, "__mode": "compat"})
            ))
        );
        assert!(parsed(&["inspect"]).is_err());
        assert!(parsed(&["inspect", "a", "b"]).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_compat_claude_bundle_reports_inline_mcp_components_and_unmapped_fields() {
        let dir = std::env::temp_dir().join(format!("dim-cli-ts-stack-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(dir.join("skills/a")).unwrap();
        std::fs::create_dir_all(dir.join("skills/b")).unwrap();
        std::fs::create_dir_all(dir.join("skills/c")).unwrap();
        for skill in ["a", "b", "c"] {
            std::fs::write(
                dir.join("skills").join(skill).join("SKILL.md"),
                format!("---\nname: {skill}\ndescription: Skill {skill}\n---\n"),
            )
            .unwrap();
        }
        std::fs::create_dir_all(dir.join("hooks")).unwrap();
        std::fs::write(
            dir.join("hooks/hooks.json"),
            json!({
                "hooks": {
                    "PreToolUse": [{"hooks": [{"type": "command", "command": "echo pre"}]}],
                    "PostToolUse": [{"hooks": [{"type": "command", "command": "echo post"}]}]
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("commands")).unwrap();
        std::fs::write(
            dir.join(".claude-plugin/plugin.json"),
            json!({
                "name": "ts-stack",
                "version": "1.2.0",
                "mcpServers": {
                    "ts-helper": {
                        "command": "node",
                        "args": ["${CLAUDE_PLUGIN_ROOT}/mcp/server.js"]
                    }
                },
                "lspServers": {"ts": {"command": "typescript-language-server"}},
                "statusLine": {"type": "command", "command": "echo status"}
            })
            .to_string(),
        )
        .unwrap();

        let report = inspect_local_dir(&dir, Some("./ts-stack"), None).unwrap();
        let real_root = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(report.name, "ts-stack");
        assert_eq!(report.version.as_deref(), Some("1.2.0"));
        assert_eq!(report.format, "compat/claude");
        assert!(!report.installed);

        let rendered = format_inspect_report(&report);
        assert!(
            rendered.contains("Package: ts-stack v1.2.0 (format: compat/claude)"),
            "{rendered}"
        );
        assert!(
            rendered.contains(&format!("Root:    {}", real_root.display())),
            "{rendered}"
        );
        assert!(
            rendered.contains("skills   enabled   3 skills (skills/)"),
            "{rendered}"
        );
        assert!(
            rendered.contains("hooks    enabled   2 handlers (PreToolUse, PostToolUse)"),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                r#"mcp      enabled   1 inline server ("ts-helper" from .claude-plugin/plugin.json)"#
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "- ts-helper [stdio]: node {}/mcp/server.js",
                real_root.display()
            )),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "WARN [unmapped_field] lspServers is not supported in compat manifests; bridge LSP via a runtime plugin"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "WARN [unmapped_field] statusLine is not supported; use a session-panel UI extension instead"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "WARN [unmapped_field] commands/ slash-command markdown files are ignored; expose workflows as skills/"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "dimcode plugin install ./ts-stack --no-enable   (install without starting MCP servers yet)"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "dimcode plugin install ./ts-stack               (install and enable immediately)"
            ),
            "{rendered}"
        );

        let json_value = serde_json::to_value(&report).unwrap();
        assert_eq!(json_value["name"], "ts-stack");
        assert_eq!(json_value["format"], "compat/claude");
        assert_eq!(json_value["components"]["mcp"]["inline"], true);
        assert_eq!(
            json_value["components"]["mcp"]["sourceFile"],
            ".claude-plugin/plugin.json"
        );
        assert_eq!(
            json_value["components"]["mcp"]["servers"][0]["name"],
            "ts-helper"
        );
        assert_eq!(
            json_value["components"]["mcp"]["servers"][0]["transport"],
            "stdio"
        );
        assert_eq!(
            json_value["installOptions"]["noEnable"],
            "dimcode plugin install ./ts-stack --no-enable"
        );
        assert_eq!(
            json_value["installOptions"]["default"],
            "dimcode plugin install ./ts-stack"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_native_and_codex_bundles_report_expected_components_and_confine_paths() {
        let native_dir =
            std::env::temp_dir().join(format!("dim-cli-native-inspect-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&native_dir).unwrap();
        std::fs::write(
            native_dir.join("dim-plugin.json"),
            json!({
                "name": "context-meter",
                "version": "0.1.0",
                "ui": {
                    "version": 1,
                    "root": "ui",
                    "panels": [{
                        "id": "meter",
                        "title": {"default": "Meter"},
                        "entry": "panel.js",
                        "placement": "session-panel",
                        "requires": ["session.context.usage"],
                        "methods": []
                    }]
                }
            })
            .to_string(),
        )
        .unwrap();
        let native_report = inspect_local_dir(&native_dir, Some("./context-meter"), None).unwrap();
        assert_eq!(native_report.format, "native");
        let native_rendered = format_inspect_report(&native_report);
        assert!(
            native_rendered.contains("Package: context-meter v0.1.0 (format: native)"),
            "{native_rendered}"
        );
        assert!(
            native_rendered.contains("ui       enabled   1 panel (meter)"),
            "{native_rendered}"
        );

        let codex_dir =
            std::env::temp_dir().join(format!("dim-cli-codex-inspect-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(codex_dir.join(".codex-plugin")).unwrap();
        std::fs::create_dir_all(codex_dir.join("bin")).unwrap();
        std::fs::write(codex_dir.join("bin/tool"), "#!/bin/sh\n").unwrap();
        std::fs::write(
            codex_dir.join(".mcp.json"),
            json!({"mcpServers": {"api": {"url": "https://example.com/mcp"}}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            codex_dir.join(".codex-plugin/plugin.json"),
            json!({"name": "codex-kit", "hooks": "../outside.json"}).to_string(),
        )
        .unwrap();
        let codex_report = inspect_local_dir(&codex_dir, Some("./codex-kit"), None).unwrap();
        assert_eq!(codex_report.format, "compat/codex");
        let codex_json = serde_json::to_value(&codex_report).unwrap();
        assert_eq!(codex_json["components"]["mcp"]["inline"], false);
        assert_eq!(codex_json["components"]["mcp"]["sourceFile"], ".mcp.json");
        assert_eq!(
            codex_json["components"]["mcp"]["servers"][0]["transport"],
            "http"
        );
        assert_eq!(codex_json["components"]["bin"]["count"], 1);
        assert!(
            codex_report.warnings.iter().any(|w| {
                w.code == "invalid_component" && w.message.contains("escapes plugin root")
            }),
            "{:?}",
            codex_report.warnings
        );

        let _ = std::fs::remove_dir_all(&native_dir);
        let _ = std::fs::remove_dir_all(&codex_dir);
    }

    #[test]
    fn inspect_native_rpc_preserves_inactive_candidate_selected_by_install_id() {
        let dir_a = std::env::temp_dir().join(format!("dim-cli-cand-a-{}", uuid::Uuid::new_v4()));
        let dir_b = std::env::temp_dir().join(format!("dim-cli-cand-b-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir_a.join("skills/a")).unwrap();
        std::fs::write(dir_a.join("skills/a/SKILL.md"), "# Skill A\n").unwrap();
        std::fs::write(
            dir_a.join("dim-plugin.json"),
            json!({
                "name": "shared-slot",
                "version": "1.0.0",
                "skills": "skills"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(
            dir_b.join("dim-plugin.json"),
            json!({
                "name": "shared-slot",
                "version": "2.0.0",
                "code": {"entry": "index.js"}
            })
            .to_string(),
        )
        .unwrap();

        let list = json!([{
            "name": "shared-slot",
            "use": "cand-a",
            "off": false,
            "candidates": [
                {"id": "cand-a", "source": {"path": dir_a.display().to_string()}, "kinds": ["skills"]},
                {"id": "cand-b", "source": {"path": dir_b.display().to_string()}, "kinds": ["code"]}
            ]
        }]);

        let (item_b, cand_b) =
            super::find_native_plugin(&list, "cand-b").expect("candidate b match");
        let report_b = super::inspect_from_native_rpc(item_b, cand_b);
        assert_eq!(report_b.version.as_deref(), Some("2.0.0"));
        assert_eq!(report_b.enabled, Some(false));
        assert_eq!(report_b.origin.as_deref(), Some("cand-b"));
        assert!(report_b.components.code.is_some());
        assert!(report_b.components.skills.is_none());

        let (item_slot, cand_slot) =
            super::find_native_plugin(&list, "shared-slot").expect("slot match");
        assert!(cand_slot.is_none());
        let report_slot = super::inspect_from_native_rpc(item_slot, cand_slot);
        assert_eq!(report_slot.version.as_deref(), Some("1.0.0"));
        assert_eq!(report_slot.enabled, Some(true));
        assert!(report_slot.components.skills.is_some());

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn inspect_compat_mcp_separates_disabled_warns_bad_cwd_and_quotes_hints() {
        let dir =
            std::env::temp_dir().join(format!("dim-cli-mcp preview-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(dir.join("workdir")).unwrap();
        std::fs::write(
            dir.join("dim-plugin.json"),
            json!({"name": "dual-pack", "version": "0.1.0"}).to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join(".claude-plugin/plugin.json"),
            json!({
                "name": "dual-pack",
                "version": "1.0.0",
                "mcpServers": {
                    "active-srv": {
                        "command": "node",
                        "args": ["server.js"],
                        "cwd": "workdir"
                    },
                    "disabled-srv": {
                        "command": "node",
                        "args": ["off.js"],
                        "enabled": false
                    },
                    "missing-cwd-srv": {
                        "command": "node",
                        "args": ["bad.js"],
                        "cwd": "does-not-exist"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let report = inspect_local_dir(&dir, Some("./my dual pack"), Some("compat")).unwrap();
        let mcp = report.components.mcp.as_ref().expect("mcp component");
        assert_eq!(mcp.state, "enabled");
        assert_eq!(mcp.servers.len(), 2, "{:?}", mcp.servers);
        assert!(
            mcp.servers
                .iter()
                .any(|s| s.name == "active-srv" && s.enabled)
        );
        assert!(
            mcp.servers
                .iter()
                .any(|s| s.name == "disabled-srv" && !s.enabled)
        );
        assert!(!mcp.servers.iter().any(|s| s.name == "missing-cwd-srv"));
        assert!(
            report.warnings.iter().any(|w| {
                w.code == "invalid_component"
                    && w.message.contains("missing-cwd-srv")
                    && w.message.contains("cwd directory does not exist")
            }),
            "{:?}",
            report.warnings
        );

        let rendered = format_inspect_report(&report);
        assert!(
            rendered.contains(
                r#"mcp      enabled   1 inline server ("active-srv" from .claude-plugin/plugin.json)"#
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                r#"mcp      disabled  1 inline server ("disabled-srv" from .claude-plugin/plugin.json)"#
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains("- disabled-srv [stdio, disabled]: node off.js"),
            "{rendered}"
        );
        assert!(!rendered.contains("missing-cwd-srv [stdio]"), "{rendered}");

        let options = report.install_options.as_ref().expect("install options");
        assert_eq!(
            options.no_enable,
            "dimcode plugin install './my dual pack' --format compat --no-enable"
        );
        assert_eq!(
            options.default,
            "dimcode plugin install './my dual pack' --format compat"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_compat_mcp_oauth_resource_url_matches_shared_fixtures() {
        #[derive(serde::Deserialize)]
        struct OAuthUrlFixtures {
            valid: Vec<String>,
            invalid: Vec<String>,
        }

        let fixtures: OAuthUrlFixtures = serde_json::from_str(include_str!(
            "../../../../runtime/fixtures/oauth-resource-urls.json"
        ))
        .unwrap();

        let dir =
            std::env::temp_dir().join(format!("dim-cli-oauth-resource-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();

        let mut servers = serde_json::Map::new();
        for (index, url) in fixtures.valid.iter().enumerate() {
            servers.insert(
                format!("valid-{index}"),
                json!({
                    "command": "node",
                    "args": ["server.js"],
                    "oauth_resource": url
                }),
            );
        }
        for (index, url) in fixtures.invalid.iter().enumerate() {
            servers.insert(
                format!("invalid-{index}"),
                json!({
                    "command": "node",
                    "args": ["server.js"],
                    "oauth_resource": url
                }),
            );
        }
        std::fs::write(
            dir.join(".claude-plugin/plugin.json"),
            json!({
                "name": "oauth-check",
                "version": "1.0.0",
                "mcpServers": servers
            })
            .to_string(),
        )
        .unwrap();

        let report = inspect_local_dir(&dir, None, Some("compat")).unwrap();
        let mcp = report.components.mcp.as_ref().expect("mcp component");
        for (index, url) in fixtures.valid.iter().enumerate() {
            let id = format!("valid-{index}");
            assert!(
                mcp.servers
                    .iter()
                    .any(|server| server.name == id && server.command.as_deref() == Some("node")),
                "expected valid oauth_resource {url:?} to keep stdio server {id}: {:?}",
                report.warnings
            );
        }
        for (index, url) in fixtures.invalid.iter().enumerate() {
            let id = format!("invalid-{index}");
            assert!(
                !mcp.servers.iter().any(|server| server.name == id),
                "expected invalid oauth_resource {url:?} to omit server {id}"
            );
            assert!(
                report.warnings.iter().any(|warning| {
                    warning.message.contains(&id)
                        && warning
                            .message
                            .contains("oauth_resource must be an absolute http(s) URL")
                }),
                "expected warning for invalid oauth_resource {url:?}: {:?}",
                report.warnings
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_local_dir_reports_binary_code_runtime() {
        let dir = std::env::temp_dir().join(format!("dim-inspect-bin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/driver"), b"bin").unwrap();
        std::fs::write(
            dir.join("dim-plugin.json"),
            json!({
                "name": "bin-demo",
                "code": {
                    "runtime": "binary",
                    "entry": "bin/driver"
                }
            })
            .to_string(),
        )
        .unwrap();

        let report = inspect_local_dir(&dir, None, None).unwrap();
        let code = report.components.code.as_ref().expect("code component");
        assert_eq!(code.entry, "bin/driver");
        assert_eq!(code.runtime.as_deref(), Some("binary"));
        assert!(code.isolated);
        let rendered = format_inspect_report(&report);
        assert!(
            rendered.contains("bin/driver (binary)"),
            "expected binary mode in rendered inspect output:\n{rendered}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
