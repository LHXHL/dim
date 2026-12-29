use super::PluginError;
use dim_agent_capabilities::methods::RpcError;
use serde_json::{Map, Value};

pub(super) fn error(error: PluginError) -> RpcError {
    let mut rpc = RpcError::service(error.code, description(error.code));
    if is_static_contract_code(error.code)
        && let Some(data) = &mut rpc.data
    {
        data.details
            .insert("errorCode".into(), Value::String(error.code.into()));
    }
    rpc
}

fn is_static_contract_code(code: &str) -> bool {
    matches!(
        code,
        "unknown_manifest_field"
            | "invalid_method_name"
            | "invalid_management_namespace"
            | "invalid_ui_placement"
            | "invalid_ui_requires"
            | "outside_instance_scope"
    )
}

fn classify_static_error(raw: &str) -> Option<(&'static str, &'static str)> {
    if raw.starts_with("unknown_manifest_field:") {
        Some((
            "unknown_manifest_field",
            description("unknown_manifest_field"),
        ))
    } else if raw.contains("Invalid management namespace")
        || raw.contains("Invalid management contribution")
        || raw.contains("invalid Session namespace ")
    {
        Some((
            "invalid_management_namespace",
            description("invalid_management_namespace"),
        ))
    } else if raw.contains("invalid methods for namespace ")
        || raw.contains("UI method names must be valid and unique")
    {
        Some(("invalid_method_name", description("invalid_method_name")))
    } else if raw.contains("Unsupported UI panel placement") {
        Some(("invalid_ui_placement", description("invalid_ui_placement")))
    } else if raw.contains("Unsupported UI panel capability") {
        Some(("invalid_ui_requires", description("invalid_ui_requires")))
    } else if raw.contains("dim-plugin.json code.entry runs in \"process\" scope") {
        Some((
            "outside_instance_scope",
            description("outside_instance_scope"),
        ))
    } else {
        None
    }
}

pub(super) fn description(code: &str) -> &'static str {
    match code {
        "invalid_params" => "Invalid plugin request; check the required fields",
        "invalid_source" => {
            "Use a local directory or an https:// or ssh:// Git URL; check the source and ref"
        }
        "invalid_id" => {
            "Installation IDs must match [a-z0-9_-]{1,64} and cannot be builtin or default"
        }
        "plugin_exists" => "This installation ID already exists",
        "plugin_not_found" => "Plugin not found or disabled; refresh the catalog",
        "slot_not_found" => {
            "Unknown plugin slot; run dimcode plugin slots to list replaceable slots"
        }
        "plugin_locked" => "This plugin is locked and cannot be disabled or replaced",
        "not_updatable" => "Local plugins cannot be updated from Git; reload them instead",
        "not_removable" => "Built-in and default plugins cannot be removed",
        "not_reloadable" => "Built-in plugins require a rebuild; replace them instead",
        "name_changed" => "Plugin name changed; install the source as a new plugin",
        "invalid_manifest" => "Invalid dim-plugin.json; check the manifest and its paths",
        "unknown_manifest_field" => {
            "dim-plugin.json contains an unknown field; allowed top-level fields are $schema, name, version, description, dependencies, code, skills, mcp, hooks, ui"
        }
        "invalid_method_name" => "Plugin method names must use lowercase snake_case",
        "invalid_management_namespace" => {
            "Management namespace must use lowercase snake_case and cannot overlap reserved namespaces"
        }
        "invalid_ui_placement" => {
            "UI panel placement is not supported; allowed placements: session-panel"
        }
        "invalid_ui_requires" => {
            "UI panel capability is not supported; allowed capabilities: session.state, session.history, session.submit, session.stop, session.context.usage, resources"
        }
        "outside_instance_scope" => {
            "code.entry runs in process scope; inject partRegistry and register a session or branch part for scoped services"
        }
        "path_outside_plugins" => {
            "Plugin directory is outside the managed root or contains a symbolic link"
        }
        "acquire_failed" => {
            "Plugin acquisition failed; check Git access and filesystem permissions"
        }
        "optional_not_found" => {
            "This release does not ship that optional plugin; refresh the catalog"
        }
        "node_unavailable" => {
            "The Node runtime could not be supplied for the plugin's dependencies"
        }
        "dependencies_failed" => {
            "The plugin's locked dependencies could not be installed; check network access"
        }
        "record_unreadable" => "Plugin configuration could not be read",
        "withdraw_failed" => {
            "Plugin content could not be withdrawn; check permissions and try again"
        }
        _ => "Plugin operation failed",
    }
}

pub(super) fn reply(method: &str, mut value: Value) -> Value {
    if method == "plugin.list" {
        if let Value::Array(items) = &mut value {
            for item in items {
                if let Value::Object(fields) = item {
                    outcome(fields);
                    if let Some(Value::Array(candidates)) = fields.get_mut("candidates") {
                        for candidate in candidates {
                            if let Some(Value::Object(source)) = candidate.get_mut("source") {
                                git_source(source);
                            }
                        }
                    }
                }
            }
        }
    } else if let Value::Object(fields) = &mut value {
        outcome(fields);
    }
    value
}

fn outcome(fields: &mut Map<String, Value>) {
    if fields.contains_key("error") {
        let classified = fields
            .get("error")
            .and_then(Value::as_str)
            .and_then(classify_static_error);
        match classified {
            Some((code, message)) => {
                fields.insert("error".into(), Value::String(message.into()));
                fields.insert("errorCode".into(), Value::String(code.into()));
            }
            None => {
                fields.insert(
                    "error".into(),
                    Value::String("Plugin content or runtime failed".into()),
                );
                fields.remove("errorCode");
            }
        }
    }
    if let Some(Value::Object(update)) = fields.get_mut("update")
        && let Some(Value::String(code)) = update.remove("reason")
    {
        update.insert("error".into(), Value::String(description(&code).into()));
    }
    if let Some(Value::Array(refused)) = fields.get_mut("refused") {
        for refusal in refused {
            let Some(entry) = refusal.as_object_mut() else {
                continue;
            };
            let reason = entry.remove("reason");
            let classified = entry
                .get("error")
                .and_then(Value::as_str)
                .and_then(classify_static_error);
            if let Some(reason) = reason {
                entry.insert("error".into(), reason);
            } else if let Some((code, message)) = classified {
                entry.insert("error".into(), Value::String(message.into()));
                entry.insert("errorCode".into(), Value::String(code.into()));
            } else {
                entry.insert(
                    "error".into(),
                    Value::String("Plugin content was refused".into()),
                );
            }
        }
    }
}

fn git_source(source: &mut Map<String, Value>) {
    if let Some(Value::String(git)) = source.get_mut("git") {
        *git = super::acquire::git_url_safe(git);
    }
}

pub(super) fn without_reasons(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(without_reasons),
        Value::Object(fields) => {
            if let Some(Value::Array(refused)) = fields.get_mut("refused") {
                for refusal in refused {
                    if let Some(entry) = refusal.as_object_mut() {
                        entry.remove("reason");
                    }
                }
            }
            if let Some(Value::Object(update)) = fields.get_mut("update") {
                update.remove("reason");
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn static_contract_errors_classify_without_echoing_untrusted_values() {
        let cases = [
            (
                "PluginFailed: invalid methods for namespace secret_ns_value",
                "invalid_method_name",
                "Plugin method names must use lowercase snake_case",
                "secret_ns_value",
            ),
            (
                "PluginFailed: Invalid management namespace (secretBadNs)",
                "invalid_management_namespace",
                "Management namespace must use lowercase snake_case and cannot overlap reserved namespaces",
                "secretBadNs",
            ),
            (
                "PluginFailed: invalid Session namespace secretSessionNs",
                "invalid_management_namespace",
                "Management namespace must use lowercase snake_case and cannot overlap reserved namespaces",
                "secretSessionNs",
            ),
            (
                "unknown_manifest_field: dim-plugin.json: unknown field `secretField`, expected one of ...",
                "unknown_manifest_field",
                "dim-plugin.json contains an unknown field; allowed top-level fields are $schema, name, version, description, dependencies, code, skills, mcp, hooks, ui",
                "secretField",
            ),
        ];
        for (raw, expected_code, expected_msg, secret) in cases {
            let replied = reply(
                "plugin.list",
                json!([{"name": "demo", "status": "failed", "error": raw}]),
            );
            assert_eq!(replied[0]["errorCode"], expected_code, "{replied}");
            assert_eq!(replied[0]["error"], expected_msg, "{replied}");
            assert!(!replied.to_string().contains(secret), "{replied}");
        }

        let generic = reply(
            "plugin.list",
            json!([{"name": "notes", "status": "failed", "error": "invalid_manifest: /Users/secret/path: EOF"}]),
        );
        assert_eq!(generic[0]["error"], "Plugin content or runtime failed");
        assert!(generic[0].get("errorCode").is_none(), "{generic}");
        assert!(!generic.to_string().contains("/Users/secret/path"));

        let refused = reply(
            "plugin.list",
            json!([{
                "name": "kit",
                "refused": [
                    {"kind": "mcp", "error": "MCP server \"leaky\" must be an object"},
                    {"kind": "ui", "error": "UI method names must be valid and unique"}
                ]
            }]),
        );
        assert_eq!(
            refused[0]["refused"][0],
            json!({"kind": "mcp", "error": "Plugin content was refused"})
        );
        assert_eq!(
            refused[0]["refused"][1],
            json!({
                "kind": "ui",
                "error": "Plugin method names must use lowercase snake_case",
                "errorCode": "invalid_method_name"
            })
        );
    }
}
