use crate::commands::plugin_dev;
use crate::model::session::PluginAction;
use crate::{
    Result,
    client::{Client, RpcError},
    sanitize::{safe, safe_line},
};
use dim_client::Message;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const USAGE: &str = "Use plugin list | slots [--json] | init <dir> [--template tool|slot|ui|pack] [--slot <SLOT>] [--force] | check [dir] [--json] | install <path|git-url|owner/repo|item@marketplace> [--ref R] [--id ID] [--replace SLOT] [--skill S ...] [--overwrite] [--format native|compat] [--no-enable] | install --optional <name> [--id ID] [--overwrite] [--no-enable] | enable <name> [--use ID|builtin|default] [--native|--compat] | disable <name> [--native|--compat] | reload <name> [--native|--compat] | update <id|name> [--ref R] [--native|--compat] | check-update [name] | remove <id|name> [--native|--compat] | marketplace <add|list|upgrade|remove|items|info|install> ...";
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

#[cfg(test)]
mod tests {
    use super::{list_line, parse};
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
}
