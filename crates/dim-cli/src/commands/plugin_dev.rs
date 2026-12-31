use crate::{Result, sanitize::safe};
use dim_agent_capabilities::{
    hooks::HookEvent, methods::valid_name, tool_registry::RUN_JS_NORMAL_MODE_NOTE,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

const RUNTIME_PACKAGE_JSON: &str = include_str!("../../../../runtime/package.json");
const SCHEMA_REF: &str = "./node_modules/dimcode/schemas/dim-plugin.schema.json";
const PACK_WINDOWS_GUARD_COMMAND: &str = "powershell -NoLogo -NoProfile -NonInteractive -InputFormat None -ExecutionPolicy Bypass -EncodedCommand JABFAHIAcgBvAHIAQQBjAHQAaQBvAG4AUAByAGUAZgBlAHIAZQBuAGMAZQA9ACcAUwB0AG8AcAAnADsAJgAoAEoAbwBpAG4ALQBQAGEAdABoACAAKABKAG8AaQBuAC0AUABhAHQAaAAgACQAZQBuAHYAOgBEAEkATQBfAFAATABVAEcASQBOAF8AUgBPAE8AVAAgAHMAYwByAGkAcAB0AHMAKQAgAGcAdQBhAHIAZAAuAHAAcwAxACkAOwBpAGYAKABUAGUAcwB0AC0AUABhAHQAaAAgAHYAYQByAGkAYQBiAGwAZQA6AEwAQQBTAFQARQBYAEkAVABDAE8ARABFACkAewBlAHgAaQB0ACAAJABMAEEAUwBUAEUAWABJAFQAQwBPAEQARQB9ACAA";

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
const UI_FIELDS: [&str; 3] = ["version", "root", "panels"];
const PANEL_FIELDS: [&str; 7] = [
    "id",
    "title",
    "icon",
    "entry",
    "placement",
    "requires",
    "methods",
];
const TITLE_FIELDS: [&str; 2] = ["default", "translations"];
const UI_METHOD_FIELDS: [&str; 2] = ["name", "scope"];
const SUPPORTED_PLACEMENTS: [&str; 1] = ["session-panel"];
const SUPPORTED_CAPABILITIES: [&str; 6] = [
    "session.state",
    "session.history",
    "session.submit",
    "session.stop",
    "session.context.usage",
    "resources",
];
const SCOPED_SERVICES: [(&str, &str); 21] = [
    ("toolRegistry", "session"),
    ("sessionMethods", "session"),
    ("submitChecks", "session"),
    ("promptSources", "session"),
    ("guideEntries", "session"),
    ("sessionLanguage", "session"),
    ("uiResources", "session"),
    ("permissionRules", "session"),
    ("timelineTree", "session"),
    ("sessionScope", "session"),
    ("sessionLifecycle", "session"),
    ("sessionEnvironments", "session"),
    ("toolHost", "session"),
    ("hookSources", "session"),
    ("prompt", "branch"),
    ("inputQueue", "branch"),
    ("agentLoop", "branch"),
    ("contextPreparation", "branch"),
    ("modelProvider", "branch"),
    ("timeline", "branch"),
    ("timelineContext", "branch"),
];

const SLOTS_USAGE: &str = "Use plugin slots [--json]";
const INIT_USAGE: &str =
    "Use plugin init <dir> [--template tool|slot|ui|pack] [--slot <SLOT>] [--force]";
const CHECK_USAGE: &str = "Use plugin check [dir] [--json]";

pub(crate) fn parse_slots(rest: Vec<String>) -> std::result::Result<(String, Value), String> {
    let mut json_out = false;
    for arg in rest {
        match arg.as_str() {
            "--json" if !json_out => json_out = true,
            _ => return Err(SLOTS_USAGE.into()),
        }
    }
    let mut params = Map::new();
    if json_out {
        params.insert("__json".into(), Value::Bool(true));
    }
    Ok(("plugin.slots".into(), Value::Object(params)))
}

pub(crate) fn parse_init(rest: Vec<String>) -> std::result::Result<(String, Value), String> {
    let mut dir = None;
    let mut template: Option<String> = None;
    let mut slot: Option<String> = None;
    let mut force = false;
    let mut iter = rest.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--template" => {
                let value = iter.next().ok_or(INIT_USAGE)?;
                if !matches!(value.as_str(), "tool" | "slot" | "ui" | "pack") {
                    return Err("--template must be tool, slot, ui or pack".into());
                }
                template = Some(value);
            }
            "--slot" => {
                let value = iter.next().ok_or(INIT_USAGE)?;
                if value.is_empty() || value.starts_with("--") {
                    return Err(INIT_USAGE.into());
                }
                slot = Some(value);
            }
            "--force" => force = true,
            value if value.starts_with("--") || dir.is_some() => return Err(INIT_USAGE.into()),
            value => dir = Some(value.to_owned()),
        }
    }
    let Some(dir) = dir else {
        return Err(INIT_USAGE.into());
    };
    let effective_template = match (template.as_deref(), slot.as_deref()) {
        (None, Some(_)) => "slot",
        (None, None) => "tool",
        (Some("slot"), None) => return Err("--template slot requires --slot <SLOT>".into()),
        (Some(other), Some(_)) if other != "slot" => {
            return Err("--slot applies only to --template slot".into());
        }
        (Some(other), _) => other,
    };
    let mut params = json!({
        "dir": dir,
        "template": effective_template,
        "force": force,
    });
    if let Some(slot) = slot {
        params["slot"] = json!(slot);
    }
    Ok(("plugin.init".into(), params))
}

pub(crate) fn parse_check(rest: Vec<String>) -> std::result::Result<(String, Value), String> {
    let mut dir = None;
    let mut json_out = false;
    for arg in rest {
        match arg.as_str() {
            "--json" if !json_out => json_out = true,
            value if value.starts_with("--") || dir.is_some() => return Err(CHECK_USAGE.into()),
            value => dir = Some(value.to_owned()),
        }
    }
    let mut params = Map::new();
    params.insert(
        "dir".into(),
        Value::String(dir.unwrap_or_else(|| ".".into())),
    );
    if json_out {
        params.insert("__json".into(), Value::Bool(true));
    }
    Ok(("plugin.check".into(), Value::Object(params)))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SlotEntry {
    pub slot: String,
    pub active: String,
    pub status: String,
    pub required_provides: Vec<String>,
    pub replace_example: String,
}

pub(crate) fn extract_slots(list: &Value) -> Vec<SlotEntry> {
    let mut slots = Vec::new();
    for item in list.as_array().into_iter().flatten() {
        if item["locked"] == true {
            continue;
        }
        let has_shipped = item["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|candidate| matches!(candidate["id"].as_str(), Some("builtin" | "default")));
        if !has_shipped {
            continue;
        }
        let Some(slot) = item["name"].as_str() else {
            continue;
        };
        let active = item["use"]
            .as_str()
            .unwrap_or(if item["off"] == true { "off" } else { "-" })
            .to_owned();
        let status = item["status"]
            .as_str()
            .unwrap_or(if item["off"] == true { "off" } else { "-" })
            .to_owned();
        let required_provides = item["provides"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        slots.push(SlotEntry {
            slot: slot.to_owned(),
            active,
            status,
            required_provides,
            replace_example: format!("dimcode plugin install <dir> --replace {slot}"),
        });
    }
    slots
}

pub(crate) fn format_slots_table(slots: &[SlotEntry]) -> String {
    let rows: Vec<[String; 5]> = slots
        .iter()
        .map(|entry| {
            let provides = if entry.required_provides.is_empty() {
                "-".to_owned()
            } else {
                entry
                    .required_provides
                    .iter()
                    .map(|service| safe(service).to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            [
                safe(&entry.slot).to_string(),
                safe(&entry.active).to_string(),
                safe(&entry.status).to_string(),
                provides,
                safe(&entry.replace_example).to_string(),
            ]
        })
        .collect();
    let headers = [
        "SLOT",
        "ACTIVE",
        "STATUS",
        "REQUIRED PROVIDES",
        "REPLACE EXAMPLE",
    ];
    let mut widths = headers.map(str::len);
    for row in &rows {
        for index in 0..4 {
            widths[index] = widths[index].max(row[index].len());
        }
    }
    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push(format!(
        "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {}",
        headers[0],
        headers[1],
        headers[2],
        headers[3],
        headers[4],
        w0 = widths[0],
        w1 = widths[1],
        w2 = widths[2],
        w3 = widths[3],
    ));
    for row in rows {
        lines.push(format!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {}",
            row[0],
            row[1],
            row[2],
            row[3],
            row[4],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3],
        ));
    }
    lines.join("\n")
}

pub(crate) fn print_slots(list: &Value, json_out: bool) -> Result<i32> {
    let slots = extract_slots(list);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&slots)?);
    } else {
        println!("{}", format_slots_table(&slots));
    }
    Ok(0)
}

pub(crate) fn pinned_rutis_version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        let parsed: Value =
            serde_json::from_str(RUNTIME_PACKAGE_JSON).expect("runtime/package.json is valid");
        parsed["dependencies"]["@arcships/rutis"]
            .as_str()
            .expect("runtime/package.json pins @arcships/rutis")
            .to_owned()
    })
}

fn slug_from_dir(dir: &str) -> String {
    let base = Path::new(dir)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("my-plugin");
    let mut slug = String::new();
    for ch in base.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || matches!(lower, '-' | '_') {
            slug.push(lower);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches(['-', '_']).to_owned();
    if slug.is_empty() || slug == "builtin" || slug == "default" {
        "my-plugin".to_owned()
    } else {
        slug.chars().take(64).collect()
    }
}

fn snake_ident(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower);
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_owned();
    match trimmed.bytes().next() {
        Some(byte) if byte.is_ascii_lowercase() => trimmed,
        _ => format!("p_{trimmed}"),
    }
}

fn pascal_ident(text: &str) -> String {
    let mut out = String::new();
    for segment in text.split(|ch: char| !ch.is_ascii_alphanumeric()) {
        let mut chars = segment.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars.map(|ch| ch.to_ascii_lowercase()));
        }
    }
    if out.is_empty() {
        "CustomPlugin".into()
    } else {
        out
    }
}

fn join_display(dir: &str, relative: &str) -> String {
    let trimmed = dir.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        relative.to_owned()
    } else {
        format!("{trimmed}/{relative}")
    }
}

pub(crate) fn run_init(params: &Value) -> Result<i32> {
    let display_dir = params["dir"].as_str().ok_or(INIT_USAGE)?;
    let template = params["template"].as_str().unwrap_or("tool");
    let slot = params["slot"].as_str();
    let force = params["force"].as_bool().unwrap_or(false);

    let target = PathBuf::from(display_dir);
    if target.exists() {
        if !target.is_dir() {
            return Err(format!(
                "target path {:?} exists and is not a directory",
                display_dir
            )
            .into());
        }
        let non_empty = std::fs::read_dir(&target)?.next().is_some();
        if non_empty && !force {
            return Err(format!(
                "target directory {:?} is not empty; pass --force to overwrite scaffold files",
                display_dir
            )
            .into());
        }
    }

    let slug = slug_from_dir(display_dir);
    let rutis_version = pinned_rutis_version();
    let files = scaffold_files(&slug, template, slot, rutis_version);

    std::fs::create_dir_all(&target)?;
    let mut created = Vec::with_capacity(files.len());
    for (relative, content) in files {
        let full = target.join(relative);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&full, content)?;
        #[cfg(unix)]
        if relative.ends_with(".sh") {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&full, std::fs::Permissions::from_mode(0o755))?;
        }
        created.push(relative);
    }

    match slot {
        Some(slot) => println!(
            "Created Dim plugin scaffold in {} (slot: {})",
            safe(display_dir),
            safe(slot)
        ),
        None => println!(
            "Created Dim plugin scaffold in {} (template: {})",
            safe(display_dir),
            safe(template)
        ),
    }
    for relative in &created {
        println!("  {}", safe(&join_display(display_dir, relative)));
    }
    println!();
    println!("Next steps:");
    if template == "pack" {
        println!("  1. dimcode plugin check {}", safe(display_dir));
        println!("  2. dimcode plugin install {}", safe(display_dir));
    } else {
        println!("  1. cd {} && npm install", safe(display_dir));
        println!("  2. dimcode plugin check {}", safe(display_dir));
        if let Some(slot) = slot {
            println!(
                "  3. dimcode plugin install {} --replace {}",
                safe(display_dir),
                safe(slot)
            );
        } else {
            println!("  3. dimcode plugin install {}", safe(display_dir));
        }
    }
    Ok(0)
}

fn scaffold_package_json(slug: &str, rutis_version: &str) -> String {
    let package = json!({
        "name": slug,
        "version": "0.1.0",
        "private": true,
        "type": "module",
        "dependencies": {
            "@arcships/rutis": rutis_version
        }
    });
    format!("{}\n", serde_json::to_string_pretty(&package).unwrap())
}

fn scaffold_tsconfig_json() -> String {
    let tsconfig = json!({
        "compilerOptions": {
            "target": "ES2023",
            "module": "NodeNext",
            "moduleResolution": "NodeNext",
            "strict": true,
            "noEmit": true,
            "skipLibCheck": true
        },
        "include": ["**/*.ts"]
    });
    format!("{}\n", serde_json::to_string_pretty(&tsconfig).unwrap())
}

fn scaffold_files(
    slug: &str,
    template: &str,
    slot: Option<&str>,
    rutis_version: &str,
) -> Vec<(&'static str, String)> {
    let snake = snake_ident(slug);
    let pascal = pascal_ident(slug);
    match template {
        "slot" => {
            let slot_name = slot.unwrap_or("AutoReview");
            let manifest = json!({
                "$schema": SCHEMA_REF,
                "name": slot_name,
                "version": "0.1.0",
                "description": format!("Custom replacement for the {slot_name} slot"),
                "code": {
                    "entry": "index.ts",
                    "inject": ["partRegistry"]
                }
            });
            let index_ts = format!(
                "import {{ definePlugin }} from '@arcships/rutis'\n\
import type {{ ProcessContext, ProcessPluginSpec }} from 'dimcode/plugin'\n\
\n\
export default definePlugin({{\n\
  name: '{pascal}',\n\
  inject: ['partRegistry'],\n\
  async apply(ctx: ProcessContext) {{\n\
    void ctx.use('partRegistry')\n\
  }},\n\
}} satisfies ProcessPluginSpec)\n"
            );
            vec![
                (
                    "dim-plugin.json",
                    format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
                ),
                ("index.ts", index_ts),
                ("package.json", scaffold_package_json(slug, rutis_version)),
                ("tsconfig.json", scaffold_tsconfig_json()),
            ]
        }
        "ui" => {
            let panel_id = format!("{slug}-panel");
            let method_name = format!("{snake}.status");
            let manifest = json!({
                "$schema": SCHEMA_REF,
                "name": slug,
                "version": "0.1.0",
                "description": format!("UI panel plugin {slug}"),
                "code": {
                    "entry": "index.ts",
                    "inject": ["partRegistry"]
                },
                "ui": {
                    "version": 1,
                    "root": "ui",
                    "panels": [
                        {
                            "id": panel_id,
                            "title": {
                                "default": pascal
                            },
                            "entry": "panel.js",
                            "placement": "session-panel",
                            "requires": ["session.state"],
                            "methods": [
                                {
                                    "name": method_name,
                                    "scope": "session"
                                }
                            ]
                        }
                    ]
                }
            });
            let index_ts = format!(
                "import {{ definePlugin }} from '@arcships/rutis'\n\
import type {{\n\
  ProcessContext,\n\
  ProcessPluginSpec,\n\
  SessionContext,\n\
  SessionMethodCall,\n\
  SessionMethodReply,\n\
  SessionPluginSpec,\n\
}} from 'dimcode/plugin'\n\
\n\
const sessionPart = definePlugin({{\n\
  name: '{pascal}Session',\n\
  inject: ['sessionMethods'],\n\
  async apply(ctx: SessionContext) {{\n\
    await ctx.use('sessionMethods').register(\n\
      '{snake}',\n\
      [{{ name: '{method_name}', mutating: false, interruption: 'report', progress: false }}],\n\
      async (_call: SessionMethodCall): Promise<SessionMethodReply> => ({{\n\
        kind: 'value',\n\
        value: {{ ok: true }},\n\
      }}),\n\
    )\n\
  }},\n\
}} satisfies SessionPluginSpec)\n\
\n\
export default definePlugin({{\n\
  name: '{pascal}',\n\
  inject: ['partRegistry'],\n\
  async apply(ctx: ProcessContext) {{\n\
    await ctx.use('partRegistry').registerDefinition('session', '{pascal}Session', sessionPart)\n\
  }},\n\
}} satisfies ProcessPluginSpec)\n"
            );
            let panel_js = format!(
                "export function mount(root, context) {{\n\
  context.methods['{method_name}']({{}})\n\
    .then(reply => {{\n\
      root.textContent = JSON.stringify(reply)\n\
    }})\n\
  return () => {{\n\
    root.textContent = ''\n\
  }}\n\
}}\n"
            );
            vec![
                (
                    "dim-plugin.json",
                    format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
                ),
                ("index.ts", index_ts),
                ("ui/panel.js", panel_js),
                ("package.json", scaffold_package_json(slug, rutis_version)),
                ("tsconfig.json", scaffold_tsconfig_json()),
            ]
        }
        "pack" => {
            let manifest = json!({
                "$schema": SCHEMA_REF,
                "name": slug,
                "version": "0.1.0",
                "description": format!("Declarative skill and hook pack {slug}"),
                "skills": "skills",
                "hooks": "hooks/hooks.json"
            });
            let skill_md = format!(
                "---\nname: {slug}\ndescription: Guidelines provided by {slug}\n---\n\n\
                 Follow the project conventions configured by {slug}.\n"
            );
            let hooks_json = json!({
                "hooks": {
                    "PreToolUse": [
                        {
                            "hooks": [
                                {
                                    "type": "command",
                                    "command": "sh \"$DIM_PLUGIN_ROOT/scripts/guard.sh\"",
                                    "commandWindows": PACK_WINDOWS_GUARD_COMMAND,
                                    "onFailure": "block"
                                }
                            ]
                        }
                    ]
                }
            });
            let guard_sh = "#!/bin/sh\nexit 0\n".to_owned();
            let guard_ps1 = "exit 0\n".to_owned();
            vec![
                (
                    "dim-plugin.json",
                    format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
                ),
                ("skills/SKILL.md", skill_md),
                (
                    "hooks/hooks.json",
                    format!("{}\n", serde_json::to_string_pretty(&hooks_json).unwrap()),
                ),
                ("scripts/guard.sh", guard_sh),
                ("scripts/guard.ps1", guard_ps1),
            ]
        }
        _ => {
            let manifest = json!({
                "$schema": SCHEMA_REF,
                "name": slug,
                "version": "0.1.0",
                "description": format!("Custom Dim tool plugin {slug}"),
                "code": {
                    "entry": "index.ts",
                    "inject": ["partRegistry"]
                }
            });
            let index_ts = format!(
                "import {{ definePlugin }} from '@arcships/rutis'\n\
import type {{\n\
  ProcessContext,\n\
  ProcessPluginSpec,\n\
  SessionContext,\n\
  SessionPluginSpec,\n\
  ToolCall,\n\
  ToolResult,\n\
}} from 'dimcode/plugin'\n\
\n\
const toolsPart = definePlugin({{\n\
  name: '{pascal}Tools',\n\
  inject: ['toolRegistry'],\n\
  async apply(ctx: SessionContext) {{\n\
    await ctx.use('toolRegistry').register(\n\
      {{\n\
        name: '{snake}_echo',\n\
        description: 'Echo input text',\n\
        source: 'extension',\n\
        risk: 'session',\n\
        inputSchema: {{\n\
          type: 'object',\n\
          properties: {{ text: {{ type: 'string' }} }},\n\
          required: ['text'],\n\
          additionalProperties: false,\n\
        }},\n\
      }},\n\
      async (call: ToolCall): Promise<ToolResult> => {{\n\
        const text = call.arguments.text\n\
        if (typeof text !== 'string') {{\n\
          return {{ content: 'text must be a string', isError: true }}\n\
        }}\n\
        return {{ content: text }}\n\
      }},\n\
    )\n\
  }},\n\
}} satisfies SessionPluginSpec)\n\
\n\
export default definePlugin({{\n\
  name: '{pascal}',\n\
  inject: ['partRegistry'],\n\
  async apply(ctx: ProcessContext) {{\n\
    await ctx.use('partRegistry').registerDefinition('session', '{pascal}Tools', toolsPart)\n\
  }},\n\
}} satisfies ProcessPluginSpec)\n"
            );
            vec![
                (
                    "dim-plugin.json",
                    format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
                ),
                ("index.ts", index_ts),
                ("package.json", scaffold_package_json(slug, rutis_version)),
                ("tsconfig.json", scaffold_tsconfig_json()),
            ]
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pos {
    line: usize,
    column: usize,
}

#[derive(Clone, Debug)]
struct SpannedValue {
    pos: Pos,
    kind: JsonKind,
}

#[derive(Clone, Debug)]
enum JsonKind {
    Null,
    Bool(bool),
    Number(String),
    Str(String),
    Array(Vec<SpannedValue>),
    Object(Vec<(String, Pos, SpannedValue)>),
}

impl SpannedValue {
    fn as_str(&self) -> Option<&str> {
        match &self.kind {
            JsonKind::Str(text) => Some(text),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self.kind {
            JsonKind::Bool(value) => Some(value),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match &self.kind {
            JsonKind::Number(text) => text.parse::<u64>().ok(),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[SpannedValue]> {
        match &self.kind {
            JsonKind::Array(items) => Some(items),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&[(String, Pos, SpannedValue)]> {
        match &self.kind {
            JsonKind::Object(entries) => Some(entries),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<(Pos, &SpannedValue)> {
        self.as_object()?
            .iter()
            .rev()
            .find(|(name, _, _)| name == key)
            .map(|(_, pos, value)| (*pos, value))
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    offset: usize,
    line: usize,
    column: usize,
}

struct JsonSyntaxError {
    pos: Pos,
    message: String,
}

impl<'a> JsonParser<'a> {
    fn parse(input: &'a str) -> std::result::Result<SpannedValue, JsonSyntaxError> {
        let mut parser = Self {
            bytes: input.as_bytes(),
            offset: 0,
            line: 1,
            column: 1,
        };
        parser.skip_ws();
        let value = parser.parse_value()?;
        parser.skip_ws();
        if parser.offset < parser.bytes.len() {
            return Err(parser.err("trailing characters after JSON value"));
        }
        Ok(value)
    }

    fn pos(&self) -> Pos {
        Pos {
            line: self.line,
            column: self.column,
        }
    }

    fn err(&self, message: impl Into<String>) -> JsonSyntaxError {
        JsonSyntaxError {
            pos: self.pos(),
            message: message.into(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.offset).copied()
    }

    fn advance_byte(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.offset)?;
        self.offset += 1;
        if byte == b'\n' {
            self.line += 1;
            self.column = 1;
        } else if (byte & 0b1100_0000) != 0b1000_0000 {
            self.column += 1;
        }
        Some(byte)
    }

    fn skip_ws(&mut self) {
        while let Some(byte) = self.peek() {
            if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
                self.advance_byte();
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self) -> std::result::Result<SpannedValue, JsonSyntaxError> {
        self.skip_ws();
        let pos = self.pos();
        match self.peek() {
            Some(b'{') => self.parse_object(pos),
            Some(b'[') => self.parse_array(pos),
            Some(b'"') => self.parse_string().map(|text| SpannedValue {
                pos,
                kind: JsonKind::Str(text),
            }),
            Some(b't') => self.parse_literal("true", pos, JsonKind::Bool(true)),
            Some(b'f') => self.parse_literal("false", pos, JsonKind::Bool(false)),
            Some(b'n') => self.parse_literal("null", pos, JsonKind::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number(pos),
            Some(_) => Err(self.err("unexpected token in JSON")),
            None => Err(self.err("unexpected end of JSON input")),
        }
    }

    fn parse_literal(
        &mut self,
        literal: &str,
        pos: Pos,
        kind: JsonKind,
    ) -> std::result::Result<SpannedValue, JsonSyntaxError> {
        for expected in literal.bytes() {
            if self.advance_byte() != Some(expected) {
                return Err(JsonSyntaxError {
                    pos,
                    message: format!("expected {literal}"),
                });
            }
        }
        Ok(SpannedValue { pos, kind })
    }

    fn parse_number(&mut self, pos: Pos) -> std::result::Result<SpannedValue, JsonSyntaxError> {
        let start = self.offset;
        if self.peek() == Some(b'-') {
            self.advance_byte();
        }
        match self.peek() {
            Some(b'0') => {
                self.advance_byte();
            }
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.advance_byte();
                }
            }
            _ => return Err(self.err("invalid number")),
        }
        if self.peek() == Some(b'.') {
            self.advance_byte();
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(self.err("expected digit after decimal point"));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.advance_byte();
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.advance_byte();
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.advance_byte();
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(self.err("expected exponent digit"));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.advance_byte();
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.offset])
            .unwrap_or_default()
            .to_owned();
        Ok(SpannedValue {
            pos,
            kind: JsonKind::Number(text),
        })
    }

    fn parse_string(&mut self) -> std::result::Result<String, JsonSyntaxError> {
        let start_pos = self.pos();
        if self.advance_byte() != Some(b'"') {
            return Err(self.err("expected string"));
        }
        let mut out = String::new();
        while self.offset < self.bytes.len() {
            let byte = self.bytes[self.offset];
            if byte == b'"' {
                self.advance_byte();
                return Ok(out);
            }
            if byte == b'\\' {
                self.advance_byte();
                let escaped = self.advance_byte().ok_or_else(|| JsonSyntaxError {
                    pos: start_pos,
                    message: "unterminated escape sequence".into(),
                })?;
                match escaped {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.advance_byte() != Some(b'\\')
                                || self.advance_byte() != Some(b'u')
                            {
                                return Err(self.err("expected low surrogate escape"));
                            }
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(self.err("invalid low surrogate escape"));
                            }
                            let combined = 0x10000
                                + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(combined)
                                .ok_or_else(|| self.err("invalid unicode scalar"))?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| self.err("invalid unicode escape"))?;
                            out.push(ch);
                        }
                    }
                    _ => return Err(self.err("invalid escape sequence")),
                }
            } else if byte < 0x20 {
                return Err(self.err("unescaped control character in string"));
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.offset..])
                    .map_err(|_| self.err("invalid UTF-8"))?;
                let ch = rest.chars().next().unwrap();
                for _ in 0..ch.len_utf8() {
                    self.advance_byte();
                }
                out.push(ch);
            }
        }
        Err(JsonSyntaxError {
            pos: start_pos,
            message: "unterminated string literal".into(),
        })
    }

    fn parse_hex4(&mut self) -> std::result::Result<u16, JsonSyntaxError> {
        let mut value = 0u16;
        for _ in 0..4 {
            let digit = self
                .advance_byte()
                .ok_or_else(|| self.err("incomplete unicode escape"))?;
            let nibble = match digit {
                b'0'..=b'9' => u16::from(digit - b'0'),
                b'a'..=b'f' => u16::from(digit - b'a' + 10),
                b'A'..=b'F' => u16::from(digit - b'A' + 10),
                _ => return Err(self.err("invalid hex digit in unicode escape")),
            };
            value = (value << 4) | nibble;
        }
        Ok(value)
    }

    fn parse_array(&mut self, pos: Pos) -> std::result::Result<SpannedValue, JsonSyntaxError> {
        self.advance_byte();
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.advance_byte();
            return Ok(SpannedValue {
                pos,
                kind: JsonKind::Array(items),
            });
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.advance_byte();
                    self.skip_ws();
                }
                Some(b']') => {
                    self.advance_byte();
                    return Ok(SpannedValue {
                        pos,
                        kind: JsonKind::Array(items),
                    });
                }
                _ => return Err(self.err("expected ',' or ']' in array")),
            }
        }
    }

    fn parse_object(&mut self, pos: Pos) -> std::result::Result<SpannedValue, JsonSyntaxError> {
        self.advance_byte();
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.advance_byte();
            return Ok(SpannedValue {
                pos,
                kind: JsonKind::Object(entries),
            });
        }
        loop {
            self.skip_ws();
            let key_pos = self.pos();
            if self.peek() != Some(b'"') {
                return Err(self.err("expected object field name"));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.advance_byte() != Some(b':') {
                return Err(self.err("expected ':' after object field name"));
            }
            let value = self.parse_value()?;
            entries.push((key, key_pos, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.advance_byte();
                    self.skip_ws();
                }
                Some(b'}') => {
                    self.advance_byte();
                    return Ok(SpannedValue {
                        pos,
                        kind: JsonKind::Object(entries),
                    });
                }
                _ => return Err(self.err("expected ',' or '}' in object")),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckReport {
    pub ok: bool,
    pub dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub kinds: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_summary: Option<String>,
    pub errors: Vec<Diagnostic>,
    pub warnings: Vec<Diagnostic>,
}

impl CheckReport {
    fn error(
        &mut self,
        code: &'static str,
        file: impl Into<String>,
        pos: Pos,
        message: impl Into<String>,
        hint: Option<String>,
    ) {
        self.errors.push(Diagnostic {
            severity: Severity::Error,
            code,
            file: file.into(),
            line: pos.line,
            column: pos.column,
            message: message.into(),
            hint,
        });
    }

    fn warning(
        &mut self,
        code: &'static str,
        file: impl Into<String>,
        pos: Pos,
        message: impl Into<String>,
        hint: Option<String>,
    ) {
        self.warnings.push(Diagnostic {
            severity: Severity::Warning,
            code,
            file: file.into(),
            line: pos.line,
            column: pos.column,
            message: message.into(),
            hint,
        });
    }
}

pub(crate) fn run_check(params: &Value) -> Result<i32> {
    let display_dir = params["dir"].as_str().unwrap_or(".");
    let json_out = params["__json"].as_bool().unwrap_or(false);
    let report = check_plugin_dir(display_dir);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", format_check_report(&report));
    }
    Ok(if report.ok { 0 } else { 1 })
}

pub(crate) fn format_check_report(report: &CheckReport) -> String {
    let mut lines = vec![format!("Checking {} ...", safe(&report.dir))];
    let diagnostics: Vec<&Diagnostic> =
        report.errors.iter().chain(report.warnings.iter()).collect();
    if !report.errors.is_empty() {
        for diag in diagnostics {
            let label = match diag.severity {
                Severity::Error => "ERROR",
                Severity::Warning => "WARN",
            };
            lines.push(String::new());
            lines.push(format!(
                "  {label} [{}] {}:{}:{}",
                diag.code,
                safe(&diag.file),
                diag.line,
                diag.column
            ));
            lines.push(format!("        {}", safe(&diag.message)));
            if let Some(hint) = &diag.hint {
                lines.push(format!("        {}", safe(hint)));
            }
        }
        lines.push(String::new());
        lines.push(format!(
            "Check failed: {}, {}.",
            plural(report.errors.len(), "error", "errors"),
            plural(report.warnings.len(), "warning", "warnings")
        ));
        return lines.join("\n");
    }

    if let Some(name) = &report.name {
        let kinds = if report.kinds.is_empty() {
            String::new()
        } else {
            format!(" ({})", report.kinds.join(", "))
        };
        lines.push(format!("  manifest   ok  name={:?}{kinds}", safe(name)));
    }
    if let Some(hooks) = &report.hooks_summary {
        lines.push(format!("  hooks      ok  {hooks}"));
    }
    if let Some(ui) = &report.ui_summary {
        lines.push(format!("  ui         ok  {ui}"));
    }
    for warning in &report.warnings {
        lines.push(String::new());
        lines.push(format!(
            "  WARN [{}] {}:{}:{}",
            warning.code,
            safe(&warning.file),
            warning.line,
            warning.column
        ));
        lines.push(format!("       {}", safe(&warning.message)));
        if let Some(hint) = &warning.hint {
            lines.push(format!("       {}", safe(hint)));
        }
    }
    lines.push(format!(
        "Check passed: 0 errors, {}.",
        plural(report.warnings.len(), "warning", "warnings")
    ));
    lines.join("\n")
}

fn plural(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("{count} {singular}")
    } else {
        format!("{count} {plural}")
    }
}

fn is_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn is_root_relative(value: &str) -> bool {
    let path = Path::new(value);
    !value.is_empty()
        && !value.contains(['\\', '\0', '?', '#'])
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
}

fn is_valid_panel_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || index > 0 && matches!(byte, b'-' | b'_')
        })
}

fn uses_bare_relative_command(command: &str) -> bool {
    let trimmed = command.trim_start();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn suggest_plugin_root_command(command: &str) -> String {
    let trimmed = command.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("./")
        .or_else(|| trimmed.strip_prefix(".\\"))
    {
        format!("$DIM_PLUGIN_ROOT/{rest}")
    } else {
        let cleaned = trimmed.trim_start_matches(['.', '/', '\\']);
        format!("$DIM_PLUGIN_ROOT/{cleaned}")
    }
}

pub(crate) fn to_snake_case(name: &str) -> String {
    name.split('.')
        .map(segment_to_snake_case)
        .collect::<Vec<_>>()
        .join(".")
}

fn segment_to_snake_case(segment: &str) -> String {
    let chars: Vec<char> = segment.chars().collect();
    let mut out = String::new();
    for (index, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            let prev_lower_or_digit = index > 0
                && (chars[index - 1].is_ascii_lowercase() || chars[index - 1].is_ascii_digit());
            let next_lower = chars.get(index + 1).is_some_and(char::is_ascii_lowercase);
            let prev_upper = index > 0 && chars[index - 1].is_ascii_uppercase();
            if (prev_lower_or_digit || (prev_upper && next_lower)) && !out.ends_with('_') {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_owned();
    if trimmed.is_empty() {
        "method".into()
    } else if trimmed.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        format!("m_{trimmed}")
    } else {
        trimmed
    }
}

fn resolve_inside(root: &Path, relative: &str) -> std::result::Result<PathBuf, &'static str> {
    let path = Path::new(relative);
    if relative.is_empty() || path.is_absolute() || path.has_root() {
        return Err("must be a relative path");
    }
    let resolved = std::fs::canonicalize(root.join(path)).map_err(|_| "path does not exist")?;
    if !resolved.starts_with(root) {
        return Err("leaves the plugin directory");
    }
    Ok(resolved)
}

fn check_symlinks(root: &Path, dir: &Path, report: &mut CheckReport) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == "node_modules" || name == ".git" {
            continue;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            let inside = std::fs::canonicalize(&path)
                .map(|target| target.starts_with(root))
                .unwrap_or(false);
            if !inside {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                report.error(
                    "symlink_escape",
                    rel,
                    Pos { line: 1, column: 1 },
                    "Symbolic link escapes the plugin directory or is broken.",
                    Some("Keep all symbolic links within the plugin directory.".into()),
                );
            }
        } else if kind.is_dir() {
            check_symlinks(root, &path, report);
        }
    }
}

pub(crate) fn check_plugin_dir(display_dir: &str) -> CheckReport {
    let mut report = CheckReport {
        dir: display_dir.to_owned(),
        ..CheckReport::default()
    };
    let root = match std::fs::canonicalize(display_dir) {
        Ok(path) if path.is_dir() => path,
        Ok(_) => {
            report.error(
                "invalid_source",
                display_dir,
                Pos { line: 1, column: 1 },
                format!("{display_dir:?} is not a directory."),
                None,
            );
            return report;
        }
        Err(error) => {
            report.error(
                "invalid_source",
                display_dir,
                Pos { line: 1, column: 1 },
                format!("Cannot open directory {display_dir:?}: {error}"),
                None,
            );
            return report;
        }
    };

    check_symlinks(&root, &root, &mut report);

    let manifest_path = match resolve_inside(&root, "dim-plugin.json") {
        Ok(path) => path,
        Err(reason) => {
            report.error(
                "missing_manifest",
                "dim-plugin.json",
                Pos { line: 1, column: 1 },
                format!("Cannot read dim-plugin.json: {reason}."),
                None,
            );
            return report;
        }
    };
    let manifest_text = match std::fs::read_to_string(&manifest_path) {
        Ok(text) => text,
        Err(error) => {
            report.error(
                "invalid_manifest",
                "dim-plugin.json",
                Pos { line: 1, column: 1 },
                format!("Cannot read dim-plugin.json: {error}"),
                None,
            );
            return report;
        }
    };
    let manifest = match JsonParser::parse(&manifest_text) {
        Ok(value) => value,
        Err(error) => {
            report.error(
                "invalid_json",
                "dim-plugin.json",
                error.pos,
                format!("Invalid JSON in dim-plugin.json: {}.", error.message),
                None,
            );
            return report;
        }
    };
    let Some(entries) = manifest.as_object() else {
        report.error(
            "invalid_manifest",
            "dim-plugin.json",
            manifest.pos,
            "Manifest root must be a JSON object.",
            None,
        );
        return report;
    };

    for (key, key_pos, _) in entries {
        if !MANIFEST_FIELDS.contains(&key.as_str()) {
            report.error(
                "unknown_manifest_field",
                "dim-plugin.json",
                *key_pos,
                format!("Unknown top-level field {:?}.", key),
                Some(format!("Allowed fields: {}.", MANIFEST_FIELDS.join(", "))),
            );
        }
    }

    match manifest.get("name") {
        Some((_, value)) => match value.as_str() {
            Some(name) if !name.is_empty() && !name.chars().any(char::is_control) => {
                report.name = Some(name.to_owned());
            }
            _ => report.error(
                "invalid_manifest",
                "dim-plugin.json",
                value.pos,
                "Field \"name\" must be a non-empty string without control characters.",
                None,
            ),
        },
        None => report.error(
            "invalid_manifest",
            "dim-plugin.json",
            manifest.pos,
            "Missing required field \"name\".",
            None,
        ),
    }

    if let Some((_, value)) = manifest.get("version") {
        match value.as_str() {
            Some(version) if is_version(version) => {}
            _ => report.error(
                "invalid_manifest",
                "dim-plugin.json",
                value.pos,
                "Field \"version\" must be three dot-separated numbers (for example: \"0.1.0\").",
                None,
            ),
        }
    }

    if let Some((_, value)) = manifest.get("dependencies") {
        if value.as_str() != Some("npm") {
            report.error(
                "invalid_manifest",
                "dim-plugin.json",
                value.pos,
                "Field \"dependencies\" must be \"npm\".",
                None,
            );
        } else {
            for required_file in ["package.json", "package-lock.json"] {
                if resolve_inside(&root, required_file).is_err() {
                    report.error(
                        "invalid_manifest",
                        "dim-plugin.json",
                        value.pos,
                        format!("Field \"dependencies\" requires {required_file} in the plugin directory."),
                        None,
                    );
                }
            }
        }
    }

    if let Some((_, code)) = manifest.get("code") {
        report.kinds.push("code".into());
        validate_code(&root, code, &mut report);
    }
    if let Some((_, skills)) = manifest.get("skills") {
        report.kinds.push("skills".into());
        validate_path_field(&root, "skills", skills, true, &mut report);
    }
    if let Some((_, mcp)) = manifest.get("mcp") {
        report.kinds.push("mcp".into());
        if let Some((rel, path)) = validate_path_field(&root, "mcp", mcp, false, &mut report) {
            validate_mcp_file(&rel, &path, &mut report);
        }
    }
    if let Some((_, hooks)) = manifest.get("hooks") {
        report.kinds.push("hooks".into());
        if let Some((rel, path)) = validate_path_field(&root, "hooks", hooks, false, &mut report) {
            validate_hooks_file(&rel, &path, &mut report);
        }
    }
    if let Some((_, ui)) = manifest.get("ui") {
        report.kinds.push("ui".into());
        validate_ui(&root, ui, &mut report);
    }

    validate_package_json(&root, &mut report);

    report.ok = report.errors.is_empty();
    report
}

fn validate_path_field(
    root: &Path,
    field: &str,
    value: &SpannedValue,
    expect_dir: bool,
    report: &mut CheckReport,
) -> Option<(String, PathBuf)> {
    let Some(rel) = value.as_str() else {
        report.error(
            "invalid_manifest",
            "dim-plugin.json",
            value.pos,
            format!("Field {:?} must be a relative path string.", field),
            None,
        );
        return None;
    };
    match resolve_inside(root, rel) {
        Ok(resolved) => {
            if expect_dir && !resolved.is_dir() {
                report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    value.pos,
                    format!("Field {:?} path {:?} is not a directory.", field, rel),
                    None,
                );
                return None;
            }
            if !expect_dir && !resolved.is_file() {
                report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    value.pos,
                    format!("Field {:?} path {:?} is not a file.", field, rel),
                    None,
                );
                return None;
            }
            Some((rel.to_owned(), resolved))
        }
        Err(reason) => {
            report.error(
                "invalid_manifest",
                "dim-plugin.json",
                value.pos,
                format!("Field {:?} path {:?} {reason}.", field, rel),
                None,
            );
            None
        }
    }
}

fn validate_code(root: &Path, code: &SpannedValue, report: &mut CheckReport) {
    let Some(entries) = code.as_object() else {
        report.error(
            "invalid_manifest",
            "dim-plugin.json",
            code.pos,
            "Field \"code\" must be an object.",
            None,
        );
        return;
    };
    for (key, key_pos, _) in entries {
        if !CODE_FIELDS.contains(&key.as_str()) {
            report.error(
                "unknown_manifest_field",
                "dim-plugin.json",
                *key_pos,
                format!("Unknown field \"code.{key}\"."),
                Some(format!(
                    "Allowed fields in code: {}.",
                    CODE_FIELDS.join(", ")
                )),
            );
        }
    }
    let explicit_runtime = match code.get("runtime") {
        Some((_, value)) => match value.as_str() {
            Some(runtime @ ("node" | "python" | "binary")) => Some(runtime),
            _ => {
                report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    value.pos,
                    "Field \"code.runtime\" must be \"node\", \"python\", or \"binary\".",
                    None,
                );
                None
            }
        },
        None => None,
    };
    let mut entry_path = None;
    match code.get("entry") {
        Some((_, value)) => {
            if let Some((rel, resolved)) =
                validate_path_field(root, "code.entry", value, false, report)
            {
                entry_path = Some((rel, resolved));
            }
        }
        None => report.error(
            "invalid_manifest",
            "dim-plugin.json",
            code.pos,
            "Missing required field \"code.entry\".",
            None,
        ),
    }
    let resolved_runtime = match (explicit_runtime, &entry_path) {
        (Some(runtime), Some((_, resolved))) => {
            let is_py = resolved.extension().and_then(|ext| ext.to_str()) == Some("py");
            if runtime == "node" && is_py {
                report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    code.get("entry").map_or(code.pos, |(_, v)| v.pos),
                    "Field \"code.entry\" for a Node plugin cannot use a .py entry.",
                    None,
                );
            } else if runtime == "python" && !is_py {
                report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    code.get("entry").map_or(code.pos, |(_, v)| v.pos),
                    "Field \"code.entry\" for a Python plugin must use a .py entry.",
                    None,
                );
            } else if runtime == "binary" {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let executable = std::fs::metadata(resolved)
                        .map(|meta| meta.permissions().mode() & 0o111 != 0)
                        .unwrap_or(false);
                    if !executable {
                        report.error(
                            "invalid_manifest",
                            "dim-plugin.json",
                            code.get("entry").map_or(code.pos, |(_, v)| v.pos),
                            "Field \"code.entry\" for a binary plugin must be executable.",
                            None,
                        );
                    }
                }
            }
            Some(runtime)
        }
        (Some(runtime), None) => Some(runtime),
        (None, Some((_, resolved))) => {
            if resolved.extension().and_then(|ext| ext.to_str()) == Some("py") {
                Some("python")
            } else {
                Some("node")
            }
        }
        (None, None) => None,
    };
    if let Some((_, isolated)) = code.get("isolated") {
        match (resolved_runtime, isolated.as_bool()) {
            (Some("python"), Some(true)) => {
                report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    isolated.pos,
                    "Field \"code.isolated\" is supported only for JavaScript/TypeScript plugins.",
                    None,
                );
            }
            (Some("binary"), Some(false)) => {
                report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    isolated.pos,
                    "Field \"code.isolated\" cannot be false for binary plugins.",
                    None,
                );
            }
            _ => {}
        }
    }
    if let Some((_, instance_names)) = code.get("instanceNames") {
        match instance_names.as_object() {
            Some(map) => {
                for (service, _, group) in map {
                    if !matches!(group.as_str(), Some("session" | "branch")) {
                        report.error(
                            "invalid_manifest",
                            "dim-plugin.json",
                            group.pos,
                            format!(
                                "Field \"code.instanceNames.{service}\" must be \"session\" or \"branch\"."
                            ),
                            None,
                        );
                    }
                }
            }
            None => report.error(
                "invalid_manifest",
                "dim-plugin.json",
                instance_names.pos,
                "Field \"code.instanceNames\" must be an object.",
                None,
            ),
        }
    }
    if let Some((_, inject)) = code.get("inject") {
        match inject.as_array() {
            Some(items) => {
                for item in items {
                    let Some(service) = item.as_str() else {
                        report.error(
                            "invalid_manifest",
                            "dim-plugin.json",
                            item.pos,
                            "Entries in \"code.inject\" must be service name strings.",
                            None,
                        );
                        continue;
                    };
                    if let Some((_, scope)) =
                        SCOPED_SERVICES.iter().find(|(known, _)| *known == service)
                    {
                        report.error(
                            "outside_instance_scope",
                            "dim-plugin.json",
                            item.pos,
                            format!(
                                "Service {:?} belongs to {:?} scope and cannot be injected at process scope.",
                                service, scope
                            ),
                            Some(format!(
                                "Inject \"partRegistry\" in code.inject and call partRegistry.registerDefinition({:?}, ...).",
                                scope
                            )),
                        );
                    }
                }
            }
            None => report.error(
                "invalid_manifest",
                "dim-plugin.json",
                inject.pos,
                "Field \"code.inject\" must be an array of strings.",
                None,
            ),
        }
    }
    if resolved_runtime != Some("binary")
        && let Some((rel, resolved)) = entry_path
        && let Ok(source) = std::fs::read_to_string(&resolved)
        && source.contains("toolRegistry")
        && (source.contains("'run_js'") || source.contains("\"run_js\""))
    {
        report.warning(
            "run_js_normal_mode",
            rel,
            Pos { line: 1, column: 1 },
            RUN_JS_NORMAL_MODE_NOTE,
            None,
        );
    }
}

fn validate_mcp_file(rel: &str, path: &Path, report: &mut CheckReport) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            report.error(
                "invalid_mcp",
                rel,
                Pos { line: 1, column: 1 },
                format!("Cannot read MCP document: {error}"),
                None,
            );
            return;
        }
    };
    let doc = match JsonParser::parse(&text) {
        Ok(doc) => doc,
        Err(error) => {
            report.error(
                "invalid_json",
                rel,
                error.pos,
                format!("Invalid JSON in {rel}: {}.", error.message),
                None,
            );
            return;
        }
    };
    match doc.get("mcpServers") {
        Some((_, servers)) if servers.as_object().is_some() => {}
        Some((_, servers)) => report.error(
            "invalid_mcp",
            rel,
            servers.pos,
            "Field \"mcpServers\" must be a JSON object.",
            None,
        ),
        None => report.error(
            "invalid_mcp",
            rel,
            doc.pos,
            "MCP document must contain an \"mcpServers\" object.",
            None,
        ),
    }
}

fn validate_hooks_file(rel: &str, path: &Path, report: &mut CheckReport) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            report.error(
                "invalid_hooks",
                rel,
                Pos { line: 1, column: 1 },
                format!("Cannot read hooks document: {error}"),
                None,
            );
            return;
        }
    };
    let doc = match JsonParser::parse(&text) {
        Ok(doc) => doc,
        Err(error) => {
            report.error(
                "invalid_json",
                rel,
                error.pos,
                format!("Invalid JSON in {rel}: {}.", error.message),
                None,
            );
            return;
        }
    };
    let Some((_, hooks_obj)) = doc.get("hooks") else {
        report.error(
            "invalid_hooks",
            rel,
            doc.pos,
            "Hooks document must contain a \"hooks\" object.",
            None,
        );
        return;
    };
    let Some(events) = hooks_obj.as_object() else {
        report.error(
            "invalid_hooks",
            rel,
            hooks_obj.pos,
            "Field \"hooks\" must be a JSON object.",
            None,
        );
        return;
    };

    let mut handler_count = 0usize;
    let mut details = Vec::new();
    for (event, event_pos, groups_val) in events {
        if HookEvent::from_name(event).is_none() {
            report.warning(
                "unsupported_hook_event",
                rel,
                *event_pos,
                format!("Hook event {:?} is not supported by Dim.", event),
                None,
            );
        }
        let Some(groups) = groups_val.as_array() else {
            report.error(
                "invalid_hooks",
                rel,
                groups_val.pos,
                format!("Hook event {:?} must map to an array of groups.", event),
                None,
            );
            continue;
        };
        for group in groups {
            let Some((_, handlers_val)) = group.get("hooks") else {
                continue;
            };
            let Some(handlers) = handlers_val.as_array() else {
                report.error(
                    "invalid_hooks",
                    rel,
                    handlers_val.pos,
                    "Hook group field \"hooks\" must be an array.",
                    None,
                );
                continue;
            };
            for handler in handlers {
                handler_count += 1;
                let on_failure = handler
                    .get("onFailure")
                    .and_then(|(_, value)| value.as_str())
                    .unwrap_or("continue");
                if details.len() < 3 {
                    details.push(format!("{event}, onFailure={on_failure}"));
                }
                for cmd_field in ["command", "commandWindows"] {
                    if let Some((_, cmd_val)) = handler.get(cmd_field)
                        && let Some(cmd) = cmd_val.as_str()
                        && uses_bare_relative_command(cmd)
                    {
                        let fixed = suggest_plugin_root_command(cmd);
                        report.error(
                            "invalid_relative_hook",
                            rel,
                            cmd_val.pos,
                            format!(
                                "Hook command {:?} starts with a bare relative path (runs in workspace cwd).",
                                cmd
                            ),
                            Some(format!("Fix: use {:?}.", fixed)),
                        );
                    }
                }
            }
        }
    }
    let summary_detail = if details.is_empty() {
        String::new()
    } else {
        format!(" ({})", details.join("; "))
    };
    report.hooks_summary = Some(format!(
        "{}{summary_detail}",
        plural(handler_count, "handler", "handlers")
    ));
}

fn validate_ui(root: &Path, ui: &SpannedValue, report: &mut CheckReport) {
    let Some(entries) = ui.as_object() else {
        report.error(
            "invalid_manifest",
            "dim-plugin.json",
            ui.pos,
            "Field \"ui\" must be an object.",
            None,
        );
        return;
    };
    for (key, key_pos, _) in entries {
        if !UI_FIELDS.contains(&key.as_str()) {
            report.error(
                "unknown_manifest_field",
                "dim-plugin.json",
                *key_pos,
                format!("Unknown field \"ui.{key}\"."),
                Some(format!("Allowed fields in ui: {}.", UI_FIELDS.join(", "))),
            );
        }
    }
    match ui.get("version") {
        Some((_, version)) if version.as_u64() == Some(1) => {}
        Some((_, version)) => report.error(
            "unsupported_ui_version",
            "dim-plugin.json",
            version.pos,
            "UI manifest \"version\" must be 1.",
            None,
        ),
        None => report.error(
            "invalid_manifest",
            "dim-plugin.json",
            ui.pos,
            "Missing required field \"ui.version\".",
            None,
        ),
    }

    let ui_root = match ui.get("root") {
        Some((_, value)) => match value.as_str() {
            Some(rel) if is_root_relative(rel) => match resolve_inside(root, rel) {
                Ok(dir) if dir.is_dir() => Some(dir),
                Ok(_) => {
                    report.error(
                        "invalid_manifest",
                        "dim-plugin.json",
                        value.pos,
                        format!("UI root {:?} is not a directory.", rel),
                        None,
                    );
                    None
                }
                Err(reason) => {
                    report.error(
                        "invalid_manifest",
                        "dim-plugin.json",
                        value.pos,
                        format!("UI root {:?} {reason}.", rel),
                        None,
                    );
                    None
                }
            },
            _ => {
                report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    value.pos,
                    "Field \"ui.root\" must be a root-relative directory path.",
                    None,
                );
                None
            }
        },
        None => {
            report.error(
                "invalid_manifest",
                "dim-plugin.json",
                ui.pos,
                "Missing required field \"ui.root\".",
                None,
            );
            None
        }
    };

    let Some((_, panels_val)) = ui.get("panels") else {
        report.error(
            "invalid_manifest",
            "dim-plugin.json",
            ui.pos,
            "Missing required field \"ui.panels\".",
            None,
        );
        return;
    };
    let Some(panels) = panels_val.as_array() else {
        report.error(
            "invalid_manifest",
            "dim-plugin.json",
            panels_val.pos,
            "Field \"ui.panels\" must be an array.",
            None,
        );
        return;
    };
    if panels.is_empty() {
        report.error(
            "invalid_manifest",
            "dim-plugin.json",
            panels_val.pos,
            "Field \"ui.panels\" must not be empty.",
            None,
        );
        return;
    }

    let mut panel_ids = BTreeSet::new();
    let mut placements = BTreeSet::new();
    let mut method_count = 0usize;
    for panel in panels {
        let Some(panel_entries) = panel.as_object() else {
            report.error(
                "invalid_manifest",
                "dim-plugin.json",
                panel.pos,
                "Each item in \"ui.panels\" must be an object.",
                None,
            );
            continue;
        };
        for (key, key_pos, _) in panel_entries {
            if !PANEL_FIELDS.contains(&key.as_str()) {
                report.error(
                    "unknown_manifest_field",
                    "dim-plugin.json",
                    *key_pos,
                    format!("Unknown field {:?} in UI panel.", key),
                    Some(format!(
                        "Allowed fields in panel: {}.",
                        PANEL_FIELDS.join(", ")
                    )),
                );
            }
        }
        match panel.get("id") {
            Some((_, id_val)) => match id_val.as_str() {
                Some(id) if is_valid_panel_id(id) => {
                    if !panel_ids.insert(id.to_owned()) {
                        report.error(
                            "invalid_manifest",
                            "dim-plugin.json",
                            id_val.pos,
                            format!("Duplicate UI panel id {:?}.", id),
                            None,
                        );
                    }
                }
                _ => report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    id_val.pos,
                    "UI panel \"id\" must match [a-z0-9][a-z0-9_-]{0,63}.",
                    None,
                ),
            },
            None => report.error(
                "invalid_manifest",
                "dim-plugin.json",
                panel.pos,
                "UI panel is missing required field \"id\".",
                None,
            ),
        }

        if let Some((_, title)) = panel.get("title") {
            if let Some(title_entries) = title.as_object() {
                for (key, key_pos, _) in title_entries {
                    if !TITLE_FIELDS.contains(&key.as_str()) {
                        report.error(
                            "unknown_manifest_field",
                            "dim-plugin.json",
                            *key_pos,
                            format!("Unknown field \"title.{key}\" in UI panel."),
                            Some(format!("Allowed fields: {}.", TITLE_FIELDS.join(", "))),
                        );
                    }
                }
                match title.get("default") {
                    Some((_, def)) if def.as_str().is_some_and(|s| !s.trim().is_empty()) => {}
                    Some((_, def)) => report.error(
                        "invalid_manifest",
                        "dim-plugin.json",
                        def.pos,
                        "UI panel \"title.default\" must be a non-empty string.",
                        None,
                    ),
                    None => report.error(
                        "invalid_manifest",
                        "dim-plugin.json",
                        title.pos,
                        "UI panel \"title\" is missing required field \"default\".",
                        None,
                    ),
                }
            } else {
                report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    title.pos,
                    "UI panel \"title\" must be an object.",
                    None,
                );
            }
        } else {
            report.error(
                "invalid_manifest",
                "dim-plugin.json",
                panel.pos,
                "UI panel is missing required field \"title\".",
                None,
            );
        }

        match panel.get("entry") {
            Some((_, entry_val)) => match entry_val.as_str() {
                Some(entry) if is_root_relative(entry) => {
                    if let Some(dir) = &ui_root {
                        match resolve_inside(dir, entry) {
                            Ok(path) if path.is_file() => {}
                            Ok(_) => report.error(
                                "invalid_manifest",
                                "dim-plugin.json",
                                entry_val.pos,
                                format!("UI panel entry {:?} is not a file.", entry),
                                None,
                            ),
                            Err(reason) => report.error(
                                "invalid_manifest",
                                "dim-plugin.json",
                                entry_val.pos,
                                format!("UI panel entry {:?} {reason}.", entry),
                                None,
                            ),
                        }
                    }
                }
                _ => report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    entry_val.pos,
                    "UI panel \"entry\" must be a root-relative resource path.",
                    None,
                ),
            },
            None => report.error(
                "invalid_manifest",
                "dim-plugin.json",
                panel.pos,
                "UI panel is missing required field \"entry\".",
                None,
            ),
        }

        if let Some((_, icon_val)) = panel.get("icon")
            && !icon_val.as_str().is_some_and(is_root_relative)
        {
            report.error(
                "invalid_manifest",
                "dim-plugin.json",
                icon_val.pos,
                "UI panel \"icon\" must be a root-relative resource path.",
                None,
            );
        }

        match panel.get("placement") {
            Some((_, placement_val)) => match placement_val.as_str() {
                Some(placement) if SUPPORTED_PLACEMENTS.contains(&placement) => {
                    placements.insert(placement.to_owned());
                }
                Some(placement) => report.error(
                    "invalid_ui_placement",
                    "dim-plugin.json",
                    placement_val.pos,
                    format!("UI panel placement {:?} is not supported.", placement),
                    Some(format!(
                        "Allowed placements: {}.",
                        SUPPORTED_PLACEMENTS
                            .iter()
                            .map(|item| format!("{item:?}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                ),
                None => report.error(
                    "invalid_ui_placement",
                    "dim-plugin.json",
                    placement_val.pos,
                    "UI panel \"placement\" must be a string.",
                    Some("Allowed placements: \"session-panel\".".into()),
                ),
            },
            None => report.error(
                "invalid_ui_placement",
                "dim-plugin.json",
                panel.pos,
                "UI panel is missing required field \"placement\".",
                Some("Allowed placements: \"session-panel\".".into()),
            ),
        }

        match panel.get("requires") {
            Some((_, requires_val)) => match requires_val.as_array() {
                Some(items) => {
                    let mut seen = BTreeSet::new();
                    for item in items {
                        match item.as_str() {
                            Some(capability) if SUPPORTED_CAPABILITIES.contains(&capability) => {
                                if !seen.insert(capability) {
                                    report.error(
                                        "invalid_ui_requires",
                                        "dim-plugin.json",
                                        item.pos,
                                        format!("Duplicate UI panel capability {:?}.", capability),
                                        None,
                                    );
                                }
                            }
                            Some(capability) => report.error(
                                "invalid_ui_requires",
                                "dim-plugin.json",
                                item.pos,
                                format!("UI panel capability {:?} is not supported.", capability),
                                Some(format!(
                                    "Allowed capabilities: {}.",
                                    SUPPORTED_CAPABILITIES
                                        .iter()
                                        .map(|cap| format!("{cap:?}"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )),
                            ),
                            None => report.error(
                                "invalid_ui_requires",
                                "dim-plugin.json",
                                item.pos,
                                "UI panel capability entries must be strings.",
                                None,
                            ),
                        }
                    }
                }
                None => report.error(
                    "invalid_ui_requires",
                    "dim-plugin.json",
                    requires_val.pos,
                    "UI panel \"requires\" must be an array of capability names.",
                    None,
                ),
            },
            None => report.error(
                "invalid_ui_requires",
                "dim-plugin.json",
                panel.pos,
                "UI panel is missing required field \"requires\".",
                None,
            ),
        }

        if let Some((_, methods_val)) = panel.get("methods") {
            match methods_val.as_array() {
                Some(methods) => {
                    let mut seen = BTreeSet::new();
                    for method in methods {
                        method_count += 1;
                        let Some(method_entries) = method.as_object() else {
                            report.error(
                                "invalid_manifest",
                                "dim-plugin.json",
                                method.pos,
                                "Each UI method declaration must be an object.",
                                None,
                            );
                            continue;
                        };
                        for (key, key_pos, _) in method_entries {
                            if !UI_METHOD_FIELDS.contains(&key.as_str()) {
                                report.error(
                                    "unknown_manifest_field",
                                    "dim-plugin.json",
                                    *key_pos,
                                    format!("Unknown field {:?} in UI method.", key),
                                    Some(format!(
                                        "Allowed fields: {}.",
                                        UI_METHOD_FIELDS.join(", ")
                                    )),
                                );
                            }
                        }
                        match method.get("name") {
                            Some((_, name_val)) => match name_val.as_str() {
                                Some(name) if valid_name(name) => {
                                    if !seen.insert(name.to_owned()) {
                                        report.error(
                                            "invalid_ui_method_name",
                                            "dim-plugin.json",
                                            name_val.pos,
                                            format!("Duplicate UI method name {:?}.", name),
                                            None,
                                        );
                                    }
                                }
                                Some(name) => {
                                    let suggestion = to_snake_case(name);
                                    report.error(
                                        "invalid_ui_method_name",
                                        "dim-plugin.json",
                                        name_val.pos,
                                        format!(
                                            "UI method {:?} must use lowercase snake_case (for example: {:?}).",
                                            name, suggestion
                                        ),
                                        None,
                                    );
                                }
                                None => report.error(
                                    "invalid_ui_method_name",
                                    "dim-plugin.json",
                                    name_val.pos,
                                    "UI method \"name\" must be a lowercase snake_case string.",
                                    None,
                                ),
                            },
                            None => report.error(
                                "invalid_ui_method_name",
                                "dim-plugin.json",
                                method.pos,
                                "UI method is missing required field \"name\".",
                                None,
                            ),
                        }
                        match method.get("scope") {
                            Some((_, scope_val))
                                if matches!(scope_val.as_str(), Some("session" | "branch")) => {}
                            Some((_, scope_val)) => report.error(
                                "invalid_manifest",
                                "dim-plugin.json",
                                scope_val.pos,
                                "UI method \"scope\" must be \"session\" or \"branch\".",
                                None,
                            ),
                            None => report.error(
                                "invalid_manifest",
                                "dim-plugin.json",
                                method.pos,
                                "UI method is missing required field \"scope\".",
                                None,
                            ),
                        }
                    }
                }
                None => report.error(
                    "invalid_manifest",
                    "dim-plugin.json",
                    methods_val.pos,
                    "UI panel \"methods\" must be an array.",
                    None,
                ),
            }
        } else {
            report.error(
                "invalid_manifest",
                "dim-plugin.json",
                panel.pos,
                "UI panel is missing required field \"methods\".",
                None,
            );
        }
    }

    let placement_text = if placements.is_empty() {
        "session-panel".to_owned()
    } else {
        placements.into_iter().collect::<Vec<_>>().join(", ")
    };
    report.ui_summary = Some(format!(
        "{} ({placement_text}, {})",
        plural(panels.len(), "panel", "panels"),
        plural(method_count, "method", "methods")
    ));
}

fn validate_package_json(root: &Path, report: &mut CheckReport) {
    let package_path = root.join("package.json");
    if !package_path.is_file() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&package_path) else {
        return;
    };
    let Ok(parsed) = JsonParser::parse(&text) else {
        return;
    };
    let expected = pinned_rutis_version();
    for section in ["dependencies", "devDependencies"] {
        if let Some((_, deps)) = parsed.get(section)
            && let Some((_, spec)) = deps.get("@arcships/rutis")
            && let Some(actual) = spec.as_str()
            && actual != expected
        {
            report.warning(
                "rutis_version_mismatch",
                "package.json",
                spec.pos,
                format!(
                    "@arcships/rutis is {:?}, but Dim runs {:?}.",
                    actual, expected
                ),
                Some(format!("Pin \"@arcships/rutis\" to {:?}.", expected)),
            );
        }
    }
}

pub(crate) fn runtime_enable_hints(waiting: &Value) -> Vec<&'static str> {
    let mut needs_node = false;
    let mut needs_python = false;
    for item in waiting.as_array().into_iter().flatten() {
        let Some(name) = item.as_str() else {
            continue;
        };
        if matches!(name, "session-node" | "nodeRuntime") || name.starts_with("iso-node-") {
            needs_node = true;
        } else if matches!(name, "pythonRuntime" | "py") {
            needs_python = true;
        }
    }
    let mut hints = Vec::new();
    if needs_node {
        hints.push("dimcode runtime install node");
    }
    if needs_python {
        hints.push("dimcode runtime install python");
    }
    hints
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dim-cli-plugin-dev-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn snake_case_suggestions_handle_camel_and_dotted_names() {
        assert_eq!(to_snake_case("getCostSummary"), "get_cost_summary");
        assert_eq!(
            to_snake_case("notes.getCostSummary"),
            "notes.get_cost_summary"
        );
        assert_eq!(to_snake_case("HTMLParser"), "html_parser");
    }

    #[test]
    fn slots_filter_excludes_locked_and_user_only_plugins() {
        let list = json!([
            {
                "name": "PluginManager",
                "use": "builtin",
                "status": "running",
                "locked": true,
                "candidates": [{"id": "builtin"}]
            },
            {
                "name": "CodeMode",
                "use": "builtin",
                "status": "running",
                "locked": false,
                "provides": ["codeModeSlots"],
                "candidates": [{"id": "builtin"}]
            },
            {
                "name": "AutoReview",
                "use": "builtin",
                "status": "running",
                "locked": false,
                "candidates": [{"id": "builtin"}]
            },
            {
                "name": "compat-plugins",
                "use": "default",
                "status": "pending",
                "locked": false,
                "candidates": [{"id": "default"}]
            },
            {
                "name": "custom-tool",
                "use": "custom-tool",
                "status": "running",
                "locked": false,
                "candidates": [{"id": "custom-tool"}]
            }
        ]);
        let slots = extract_slots(&list);
        let names: Vec<&str> = slots.iter().map(|s| s.slot.as_str()).collect();
        assert_eq!(names, ["CodeMode", "AutoReview", "compat-plugins"]);
        let table = format_slots_table(&slots);
        assert!(table.contains("SLOT"), "{table}");
        assert!(table.contains("REQUIRED PROVIDES"), "{table}");
        assert!(table.contains("REPLACE EXAMPLE"), "{table}");
        assert!(
            table.contains("dimcode plugin install <dir> --replace CodeMode"),
            "{table}"
        );
        assert!(table.contains("codeModeSlots"), "{table}");
    }

    #[test]
    fn all_init_templates_pin_rutis_include_schema_and_pass_check() {
        let root = temp_dir("init-all");
        let expected_rutis = pinned_rutis_version();
        let cases = [
            ("my-tool", "tool", None),
            ("my-autoreview", "slot", Some("AutoReview")),
            ("my-ui", "ui", None),
            ("my-pack", "pack", None),
        ];
        for (folder, template, slot) in cases {
            let dir = root.join(folder);
            let mut params = json!({
                "dir": dir.to_string_lossy(),
                "template": template,
                "force": false,
            });
            if let Some(slot) = slot {
                params["slot"] = json!(slot);
            }
            assert_eq!(run_init(&params).unwrap(), 0, "{template}");
            let manifest: Value =
                serde_json::from_slice(&std::fs::read(dir.join("dim-plugin.json")).unwrap())
                    .unwrap();
            assert_eq!(manifest["$schema"], SCHEMA_REF, "{template}");
            if let Some(slot) = slot {
                assert_eq!(manifest["name"], slot);
            }
            if template != "pack" {
                let pkg: Value =
                    serde_json::from_slice(&std::fs::read(dir.join("package.json")).unwrap())
                        .unwrap();
                assert_eq!(pkg["dependencies"]["@arcships/rutis"], expected_rutis);
            }
            let report = check_plugin_dir(dir.to_str().unwrap());
            assert!(report.ok, "{template}: {:?}", report.errors);
            assert!(
                report.warnings.is_empty(),
                "{template}: {:?}",
                report.warnings
            );
        }
        let non_empty = run_init(&json!({
            "dir": root.join("my-tool").to_string_lossy(),
            "template": "tool",
            "force": false,
        }))
        .unwrap_err()
        .to_string();
        assert!(
            non_empty.contains("is not empty; pass --force"),
            "{non_empty}"
        );
        assert_eq!(
            run_init(&json!({
                "dir": root.join("my-tool").to_string_lossy(),
                "template": "tool",
                "force": true,
            }))
            .unwrap(),
            0
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn check_reports_exact_locations_and_codes_for_multiple_errors() {
        let root = temp_dir("multi-error");
        std::fs::create_dir_all(root.join("hooks")).unwrap();
        std::fs::create_dir_all(root.join("ui")).unwrap();
        std::fs::write(root.join("index.ts"), "export default {}\n").unwrap();
        std::fs::write(root.join("ui/panel.js"), "export function mount() {}\n").unwrap();
        std::fs::write(
            root.join("hooks/hooks.json"),
            concat!(
                "{\n",
                "  \"hooks\": {\n",
                "    \"PreToolUse\": [{\n",
                "      \"hooks\": [{\n",
                "        \"type\": \"command\",\n",
                "        \"command\": \"./scripts/guard.sh\",\n",
                "        \"onFailure\": \"block\"\n",
                "      }]\n",
                "    }]\n",
                "  }\n",
                "}\n",
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("dim-plugin.json"),
            concat!(
                "{\n",
                "  \"$schema\": \"./node_modules/dimcode/schemas/dim-plugin.schema.json\",\n",
                "  \"name\": \"AutoReview\",\n",
                "  \"code\": { \"entry\": \"index.ts\" },\n",
                "  \"agents\": true,\n",
                "  \"hooks\": \"hooks/hooks.json\",\n",
                "  \"ui\": {\n",
                "    \"version\": 1,\n",
                "    \"root\": \"ui\",\n",
                "    \"panels\": [{\n",
                "      \"id\": \"cost-panel\",\n",
                "      \"title\": { \"default\": \"Cost\" },\n",
                "      \"entry\": \"panel.js\",\n",
                "      \"placement\": \"status-line\",\n",
                "      \"requires\": [\"resources.url\", \"session.context.usage\", \"resources\"],\n",
                "      \"methods\": [{ \"name\": \"getCostSummary\", \"scope\": \"session\" }]\n",
                "    }]\n",
                "  }\n",
                "}\n",
            ),
        )
        .unwrap();

        let report = check_plugin_dir(root.to_str().unwrap());
        assert!(!report.ok);
        let codes: BTreeMap<&str, &Diagnostic> =
            report.errors.iter().map(|diag| (diag.code, diag)).collect();
        assert_eq!(codes["unknown_manifest_field"].file, "dim-plugin.json");
        assert_eq!(codes["unknown_manifest_field"].line, 5);
        assert_eq!(codes["unknown_manifest_field"].column, 3);

        assert_eq!(codes["invalid_relative_hook"].file, "hooks/hooks.json");
        assert_eq!(codes["invalid_relative_hook"].line, 6);
        assert_eq!(codes["invalid_relative_hook"].column, 20);
        assert!(
            codes["invalid_relative_hook"]
                .hint
                .as_deref()
                .unwrap()
                .contains("$DIM_PLUGIN_ROOT/scripts/guard.sh")
        );

        assert_eq!(codes["invalid_ui_placement"].file, "dim-plugin.json");
        assert_eq!(codes["invalid_ui_placement"].line, 14);

        assert_eq!(codes["invalid_ui_requires"].file, "dim-plugin.json");
        assert_eq!(codes["invalid_ui_requires"].line, 15);
        assert!(
            codes["invalid_ui_requires"]
                .message
                .contains("resources.url")
        );
        assert!(
            !report
                .errors
                .iter()
                .any(|d| d.message.contains("session.context.usage")
                    || d.message.contains("\"resources\""))
        );

        assert_eq!(codes["invalid_ui_method_name"].file, "dim-plugin.json");
        assert_eq!(codes["invalid_ui_method_name"].line, 16);
        assert!(
            codes["invalid_ui_method_name"]
                .message
                .contains("get_cost_summary")
        );

        let rendered = format_check_report(&report);
        assert!(
            rendered.contains("ERROR [unknown_manifest_field] dim-plugin.json:5:3"),
            "{rendered}"
        );
        assert!(
            rendered.contains("ERROR [invalid_relative_hook] hooks/hooks.json:6:20"),
            "{rendered}"
        );
        assert!(
            rendered.contains("Check failed: 5 errors, 0 warnings."),
            "{rendered}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn pack_template_guard_is_executable_and_runs_through_shell_with_spaces() {
        use std::os::unix::fs::PermissionsExt;

        let root = temp_dir("pack-guard");
        let dir = root.join("my pack dir");
        assert_eq!(
            run_init(&json!({
                "dir": dir.to_string_lossy(),
                "template": "pack",
                "force": false,
            }))
            .unwrap(),
            0
        );
        let guard = dir.join("scripts/guard.sh");
        let mode = std::fs::metadata(&guard).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "guard.sh must be executable: {mode:#o}");

        let hooks: Value =
            serde_json::from_slice(&std::fs::read(dir.join("hooks/hooks.json")).unwrap()).unwrap();
        let command = hooks["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(command, "sh \"$DIM_PLUGIN_ROOT/scripts/guard.sh\"");
        let command_windows = hooks["hooks"]["PreToolUse"][0]["hooks"][0]["commandWindows"]
            .as_str()
            .unwrap();
        assert_eq!(command_windows, PACK_WINDOWS_GUARD_COMMAND);
        assert!(
            command_windows
                .split_whitespace()
                .last()
                .is_some_and(|token| token.chars().all(|c| c.is_ascii_alphanumeric())),
            "Windows guard launcher must avoid shell-sensitive characters: {command_windows}"
        );
        assert!(dir.join("scripts/guard.ps1").is_file());

        std::fs::set_permissions(&guard, std::fs::Permissions::from_mode(0o600)).unwrap();
        let status = std::process::Command::new("sh")
            .args(["-c", command])
            .env("DIM_PLUGIN_ROOT", &dir)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "generated pack guard must exit 0 even without +x: {status}"
        );

        let report = check_plugin_dir(dir.to_str().unwrap());
        assert!(report.ok, "{:?}", report.errors);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn pack_template_guard_runs_across_windows_shells_with_spaces() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let root = temp_dir("pack-guard-win");
        let dir = root.join("my pack dir");
        assert_eq!(
            run_init(&json!({
                "dir": dir.to_string_lossy(),
                "template": "pack",
                "force": false,
            }))
            .unwrap(),
            0
        );
        let guard = dir.join("scripts/guard.ps1");
        assert!(guard.is_file());

        let hooks: Value =
            serde_json::from_slice(&std::fs::read(dir.join("hooks/hooks.json")).unwrap()).unwrap();
        let command_windows = hooks["hooks"]["PreToolUse"][0]["hooks"][0]["commandWindows"]
            .as_str()
            .unwrap();
        assert_eq!(command_windows, PACK_WINDOWS_GUARD_COMMAND);

        let report = check_plugin_dir(dir.to_str().unwrap());
        assert!(report.ok, "{:?}", report.errors);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);

        let find_git_bash = || -> Option<PathBuf> {
            if let Ok(output) = Command::new("git").arg("--exec-path").output()
                && output.status.success()
            {
                let exec_path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
                for ancestor in exec_path.ancestors() {
                    for rel in ["bin\\bash.exe", "usr\\bin\\bash.exe"] {
                        let candidate = ancestor.join(rel);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
            for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
                if let Some(base) = std::env::var_os(env_key) {
                    for rel in ["Git\\bin\\bash.exe", "Git\\usr\\bin\\bash.exe"] {
                        let candidate = PathBuf::from(&base).join(rel);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
            None
        };

        let mut shells: Vec<(&str, PathBuf, Vec<&str>)> = vec![
            (
                "powershell",
                PathBuf::from("powershell.exe"),
                vec![
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    command_windows,
                ],
            ),
            (
                "cmd",
                PathBuf::from("cmd.exe"),
                vec!["/d", "/s", "/v:off", "/c", command_windows],
            ),
        ];
        if let Some(git_bash) = find_git_bash() {
            shells.push(("git-bash", git_bash, vec!["-lc", command_windows]));
        }

        let run_shell = |exe: &Path, args: &[&str], probe: &Path| {
            let mut child = Command::new(exe)
                .args(args)
                .env("DIM_PLUGIN_ROOT", &dir)
                .env("DIM_GUARD_PROBE", probe)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap_or_else(|error| panic!("failed to launch {}: {error}", exe.display()));
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(br#"{"tool_name":"wait"}"#).unwrap();
            }
            child.wait_with_output().unwrap()
        };

        let probe = root.join("ran.txt");
        std::fs::write(
            &guard,
            "Add-Content -Path $env:DIM_GUARD_PROBE -Value 'ran'\nexit 0\n",
        )
        .unwrap();
        for (label, exe, args) in &shells {
            let _ = std::fs::remove_file(&probe);
            let output = run_shell(exe, args, &probe);
            assert!(
                output.status.success(),
                "{label} allow failed: status={} stdout={} stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let recorded = std::fs::read_to_string(&probe).unwrap_or_else(|error| {
                panic!(
                    "{label} did not execute guard.ps1 ({error}): stdout={} stderr={}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
            });
            assert_eq!(
                recorded.trim(),
                "ran",
                "{label} unexpected probe output: {recorded:?}"
            );
        }

        std::fs::write(&guard, "exit 2\n").unwrap();
        for (label, exe, args) in &shells {
            let output = run_shell(exe, args, &probe);
            assert!(
                !output.status.success(),
                "{label} must propagate blocking exit"
            );
            if *label != "powershell" {
                assert_eq!(
                    output.status.code(),
                    Some(2),
                    "{label} must preserve exit code 2: {:?}",
                    output.status
                );
            }
        }

        std::fs::remove_file(&guard).unwrap();
        for (label, exe, args) in &shells {
            let output = run_shell(exe, args, &probe);
            assert!(
                !output.status.success(),
                "{label} must fail when guard.ps1 is missing"
            );
        }

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn check_plugin_dir_validates_binary_runtime_entries() {
        let root = temp_dir("binary-check");
        let valid = root.join("valid");
        std::fs::create_dir_all(valid.join("bin")).unwrap();
        let binary = valid.join("bin/driver");
        std::fs::write(&binary, [0x7f, b'E', b'L', b'F', 0xff, 0x00]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(
            valid.join("dim-plugin.json"),
            json!({
                "name": "valid-bin",
                "version": "0.1.0",
                "code": {
                    "runtime": "binary",
                    "entry": "bin/driver",
                    "provides": {"externalAgent@demo": {"describe": "async"}}
                }
            })
            .to_string(),
        )
        .unwrap();
        let report = check_plugin_dir(valid.to_str().unwrap());
        assert!(report.ok, "{:?}", report.errors);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);

        let bad_isolated = root.join("bad-isolated");
        std::fs::create_dir_all(bad_isolated.join("bin")).unwrap();
        let binary = bad_isolated.join("bin/driver");
        std::fs::write(&binary, b"bin").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(
            bad_isolated.join("dim-plugin.json"),
            json!({
                "name": "bad-isolated",
                "code": {
                    "runtime": "binary",
                    "entry": "bin/driver",
                    "isolated": false
                }
            })
            .to_string(),
        )
        .unwrap();
        let report = check_plugin_dir(bad_isolated.to_str().unwrap());
        assert!(!report.ok);
        assert!(
            report
                .errors
                .iter()
                .any(|d| d.code == "invalid_manifest" && d.message.contains("code.isolated")),
            "{:?}",
            report.errors
        );

        let bad_runtime = root.join("bad-runtime");
        std::fs::create_dir_all(&bad_runtime).unwrap();
        std::fs::write(bad_runtime.join("index.js"), "").unwrap();
        std::fs::write(
            bad_runtime.join("dim-plugin.json"),
            json!({
                "name": "bad-runtime",
                "code": {
                    "runtime": "ruby",
                    "entry": "index.js"
                }
            })
            .to_string(),
        )
        .unwrap();
        let report = check_plugin_dir(bad_runtime.to_str().unwrap());
        assert!(!report.ok);
        assert!(
            report
                .errors
                .iter()
                .any(|d| d.code == "invalid_manifest" && d.message.contains("code.runtime")),
            "{:?}",
            report.errors
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let non_exec = root.join("non-exec");
            std::fs::create_dir_all(&non_exec).unwrap();
            let file = non_exec.join("driver");
            std::fs::write(&file, b"bin").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::write(
                non_exec.join("dim-plugin.json"),
                json!({
                    "name": "non-exec",
                    "code": {
                        "runtime": "binary",
                        "entry": "driver"
                    }
                })
                .to_string(),
            )
            .unwrap();
            let report = check_plugin_dir(non_exec.to_str().unwrap());
            assert!(!report.ok);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|d| d.code == "invalid_manifest" && d.message.contains("executable")),
                "{:?}",
                report.errors
            );
        }

        std::fs::remove_dir_all(root).unwrap();
    }
}
