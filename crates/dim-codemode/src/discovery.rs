use crate::config::CodeModeConfig;
use dim_agent_types::{
    JsonSchema, ToolContent, ToolContentBlock, ToolDefinition, ToolResult, ToolSource,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DiscoveryToolType {
    Builtin,
    Extension,
    Mcp,
}

impl DiscoveryToolType {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "builtin" => Ok(Self::Builtin),
            "extension" => Ok(Self::Extension),
            "mcp" => Ok(Self::Mcp),
            other => Err(format!(
                "invalid tool type \"{other}\"; expected one of \"builtin\", \"extension\", \"mcp\""
            )),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub(crate) enum TypeFilter {
    Single(String),
    Multiple(Vec<String>),
}

impl TypeFilter {
    fn resolve(self) -> Result<HashSet<DiscoveryToolType>, String> {
        let mut set = HashSet::new();
        match self {
            Self::Single(value) => {
                set.insert(DiscoveryToolType::parse(&value)?);
            }
            Self::Multiple(values) => {
                for value in values {
                    set.insert(DiscoveryToolType::parse(&value)?);
                }
            }
        }
        Ok(set)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ListOptions {
    #[serde(rename = "type")]
    pub tool_type: Option<TypeFilter>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SearchOptions {
    #[serde(rename = "type")]
    pub tool_type: Option<TypeFilter>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiscoveryToolItem {
    pub name: String,
    #[serde(rename = "type")]
    pub tool_type: DiscoveryToolType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temporary: Option<bool>,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiscoveryPage {
    pub tools: Vec<DiscoveryToolItem>,
    pub total: usize,
    pub returned: usize,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SchemaEntry {
    pub name: String,
    pub input_schema: JsonSchema,
}

struct ClassifiedTool<'a> {
    definition: &'a ToolDefinition,
    item: DiscoveryToolItem,
    rank: u8,
}

fn parse_temporary_server(server_id: &str) -> Option<&str> {
    let rest = server_id.strip_prefix("temporary:")?;
    let (binding, display) = rest.split_once(':')?;
    if uuid::Uuid::parse_str(binding).is_ok() && !display.is_empty() {
        Some(display)
    } else {
        None
    }
}

fn classify(definition: &ToolDefinition) -> ClassifiedTool<'_> {
    if let Some(raw_server) = definition
        .metadata
        .as_ref()
        .and_then(|meta| meta.mcp_server_id.as_deref())
    {
        let (server, temporary, rank) = match parse_temporary_server(raw_server) {
            Some(display) => (display.to_owned(), true, 2),
            None => (raw_server.to_owned(), false, 3),
        };
        let original_name = definition
            .metadata
            .as_ref()
            .and_then(|meta| meta.mcp_original_tool_name.clone());
        return ClassifiedTool {
            definition,
            item: DiscoveryToolItem {
                name: definition.name.clone(),
                tool_type: DiscoveryToolType::Mcp,
                server: Some(server),
                original_name,
                temporary: Some(temporary),
                description: definition.description.clone(),
            },
            rank,
        };
    }
    let (tool_type, rank) = match definition.source {
        ToolSource::Extension => (DiscoveryToolType::Extension, 1),
        ToolSource::Builtin | ToolSource::Static | ToolSource::Dynamic => {
            (DiscoveryToolType::Builtin, 0)
        }
    };
    ClassifiedTool {
        definition,
        item: DiscoveryToolItem {
            name: definition.name.clone(),
            tool_type,
            server: None,
            original_name: None,
            temporary: None,
            description: definition.description.clone(),
        },
        rank,
    }
}

fn ordered_tools<'a>(
    definitions: &'a [ToolDefinition],
    type_filter: Option<TypeFilter>,
) -> Result<Vec<ClassifiedTool<'a>>, String> {
    let allowed_types = match type_filter {
        Some(filter) => Some(filter.resolve()?),
        None => None,
    };
    let mut classified: Vec<_> = definitions
        .iter()
        .map(classify)
        .filter(|entry| {
            allowed_types
                .as_ref()
                .is_none_or(|allowed| allowed.is_empty() || allowed.contains(&entry.item.tool_type))
        })
        .collect();
    classified.sort_by(|left, right| {
        left.rank
            .cmp(&right.rank)
            .then_with(|| left.item.server.cmp(&right.item.server))
            .then_with(|| {
                left.item
                    .original_name
                    .as_deref()
                    .unwrap_or(&left.item.name)
                    .cmp(
                        right
                            .item
                            .original_name
                            .as_deref()
                            .unwrap_or(&right.item.name),
                    )
            })
            .then_with(|| left.item.name.cmp(&right.item.name))
    });
    Ok(classified)
}

fn parse_cursor(cursor: Option<&str>) -> Result<usize, String> {
    match cursor {
        None => Ok(0),
        Some(raw) => raw
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid cursor \"{raw}\"")),
    }
}

fn paginate(
    items: Vec<DiscoveryToolItem>,
    cursor: Option<&str>,
    limit: Option<usize>,
    config: &CodeModeConfig,
) -> Result<DiscoveryPage, String> {
    let offset = parse_cursor(cursor)?;
    let max_tools = config.max_discovery_page_tools.max(1);
    let page_tool_limit = match limit {
        Some(0) => return Err("limit must be at least 1".into()),
        Some(value) => value.min(max_tools),
        None => max_tools,
    };
    let byte_budget = config.max_discovery_page_bytes.max(1);
    let total = items.len();
    if offset >= total {
        return Ok(DiscoveryPage {
            tools: Vec::new(),
            total,
            returned: 0,
            has_more: false,
            next_cursor: None,
        });
    }
    let mut page = Vec::new();
    let mut used_bytes = 0usize;
    for item in items.into_iter().skip(offset) {
        if page.len() >= page_tool_limit {
            break;
        }
        let item_bytes = serde_json::to_string(&item)
            .expect("discovery tool item serializes")
            .len()
            + 1;
        if !page.is_empty() && used_bytes.saturating_add(item_bytes) > byte_budget {
            break;
        }
        used_bytes = used_bytes.saturating_add(item_bytes);
        page.push(item);
    }
    let returned = page.len();
    let next_offset = offset + returned;
    let has_more = next_offset < total;
    Ok(DiscoveryPage {
        tools: page,
        total,
        returned,
        has_more,
        next_cursor: has_more.then(|| next_offset.to_string()),
    })
}

pub(crate) fn list_tools(
    definitions: &[ToolDefinition],
    options: ListOptions,
    config: &CodeModeConfig,
) -> Result<DiscoveryPage, String> {
    let ordered = ordered_tools(definitions, options.tool_type)?;
    let items = ordered.into_iter().map(|entry| entry.item).collect();
    paginate(items, options.cursor.as_deref(), None, config)
}

fn collect_schema_terms(value: &Value, terms: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(props)) = map.get("properties") {
                for (key, prop) in props {
                    terms.push(key.to_ascii_lowercase());
                    collect_schema_terms(prop, terms);
                }
            }
            if let Some(Value::Array(variants)) = map.get("enum") {
                for variant in variants {
                    if let Value::String(text) = variant {
                        terms.push(text.to_ascii_lowercase());
                    }
                }
            }
            if let Some(Value::String(text)) = map.get("const") {
                terms.push(text.to_ascii_lowercase());
            }
            for key in ["items", "additionalProperties"] {
                if let Some(nested) = map.get(key) {
                    collect_schema_terms(nested, terms);
                }
            }
            for key in ["anyOf", "oneOf", "allOf"] {
                if let Some(Value::Array(branches)) = map.get(key) {
                    for branch in branches {
                        collect_schema_terms(branch, terms);
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_schema_terms(item, terms);
            }
        }
        _ => {}
    }
}

fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn score_tool(entry: &ClassifiedTool<'_>, normalized_query: &str, tokens: &[String]) -> u32 {
    let name_lower = entry.item.name.to_lowercase();
    let original_lower = entry
        .item
        .original_name
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    let server_lower = entry
        .item
        .server
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    let desc_lower = entry.item.description.to_lowercase();

    let mut schema_terms = Vec::new();
    if let Ok(schema_value) = serde_json::to_value(&entry.definition.input_schema) {
        collect_schema_terms(&schema_value, &mut schema_terms);
    }
    let schema_joined = schema_terms.join(" ");

    let name_tokens: HashSet<String> = tokenize(&name_lower)
        .into_iter()
        .chain(tokenize(&original_lower))
        .collect();

    let mut score = 0u32;
    if name_lower == normalized_query
        || (!original_lower.is_empty() && original_lower == normalized_query)
    {
        score += 120;
    }
    if name_lower.contains(normalized_query)
        || (!original_lower.is_empty() && original_lower.contains(normalized_query))
    {
        score += 50;
    }
    if !server_lower.is_empty() && server_lower.contains(normalized_query) {
        score += 35;
    }
    if desc_lower.contains(normalized_query) {
        score += 25;
    }
    if !schema_joined.is_empty() && schema_joined.contains(normalized_query) {
        score += 20;
    }

    let mut matched_tokens = 0usize;
    for token in tokens {
        let mut token_hit = false;
        if name_tokens.contains(token) {
            score += 36;
            token_hit = true;
        } else if name_lower.contains(token)
            || (!original_lower.is_empty() && original_lower.contains(token))
        {
            score += 24;
            token_hit = true;
        }
        if !server_lower.is_empty() && server_lower.contains(token) {
            score += 18;
            token_hit = true;
        }
        if desc_lower.contains(token) {
            score += 10;
            token_hit = true;
        }
        if schema_terms.iter().any(|term| term == token) {
            score += 12;
            token_hit = true;
        } else if !schema_joined.is_empty() && schema_joined.contains(token) {
            score += 8;
            token_hit = true;
        }
        if token_hit {
            matched_tokens += 1;
        }
    }
    if tokens.len() > 1 && matched_tokens == tokens.len() {
        score += 20;
    }
    score
}

pub(crate) fn search_tools(
    definitions: &[ToolDefinition],
    query: &str,
    options: SearchOptions,
    config: &CodeModeConfig,
) -> Result<DiscoveryPage, String> {
    let ordered = ordered_tools(definitions, options.tool_type)?;
    let normalized = query.trim().to_lowercase();
    if normalized.is_empty() {
        let items = ordered.into_iter().map(|entry| entry.item).collect();
        return paginate(items, options.cursor.as_deref(), options.limit, config);
    }
    let tokens = tokenize(&normalized);
    let mut scored: Vec<(u32, usize, DiscoveryToolItem)> = ordered
        .into_iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let score = score_tool(&entry, &normalized, &tokens);
            (score > 0).then_some((score, index, entry.item))
        })
        .collect();
    scored.sort_by_key(|(score, index, _)| (Reverse(*score), *index));
    let items = scored.into_iter().map(|(_, _, item)| item).collect();
    paginate(items, options.cursor.as_deref(), options.limit, config)
}

pub(crate) fn schema_entries(definitions: &[ToolDefinition], names: &[String]) -> Vec<SchemaEntry> {
    let by_name: HashMap<&str, &ToolDefinition> = definitions
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for name in names {
        if !seen.insert(name.as_str()) {
            continue;
        }
        if let Some(tool) = by_name.get(name.as_str()) {
            entries.push(SchemaEntry {
                name: tool.name.clone(),
                input_schema: tool.input_schema.clone(),
            });
        }
    }
    entries
}

pub(crate) fn delegated_fingerprint(tools: &[ToolDefinition]) -> [u8; 32] {
    let mut ordered: Vec<&ToolDefinition> = tools.iter().collect();
    ordered.sort_by(|left, right| left.name.cmp(&right.name));
    let mut digest = Sha256::new();
    for tool in ordered {
        let mut value = serde_json::to_value(tool).expect("tool definition serializes");
        value.sort_all_objects();
        let bytes = serde_json::to_vec(&value).expect("tool definition serializes to bytes");
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(&bytes);
    }
    digest.finalize().into()
}

pub(crate) fn looks_like_argument_error(result: &ToolResult) -> bool {
    if result.is_error != Some(true) {
        return false;
    }
    let mut text = String::new();
    match &result.content {
        ToolContent::Text(body) => text.push_str(body),
        ToolContent::Blocks(blocks) => {
            for block in blocks {
                if let ToolContentBlock::Text { text: chunk } = block {
                    text.push_str(chunk);
                    text.push('\n');
                }
            }
        }
    }
    let lower = text.to_ascii_lowercase();
    [
        "invalid input",
        "invalid argument",
        "invalid_arguments",
        "invalid_params",
        "missing field",
        "unknown field",
        "unknown variant",
        "invalid type:",
        "expected a json object",
        "required parameter",
        "missing required",
        "must be one of",
        "expected one of",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}
