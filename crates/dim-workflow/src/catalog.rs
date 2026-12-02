//! Definition sources and listing (A.1, A.2, A.3).
//!
//! One read per operation: user definitions come from the `workflow`
//! Settings document, project definitions from `workflowFiles`, and package
//! definitions are not configured by this row yet.

use crate::definition::{Definition, DefinitionError};
use crate::document::{DefinitionEntry, DefinitionSource, WorkflowDocument};
use dim_agent_capabilities::file_storage::EntryKind;
use dim_agent_capabilities::settings::SettingsScope;
use dim_app_server::settings::workflow_files::{
    WorkflowDirectoryRequest, WorkflowFileEntry, WorkflowFilesError, WorkflowReadRequest,
    WorkflowReplaceRequest, WorkflowRoot,
};
use dim_app_server::settings::{BusinessDocument, Settings, SettingsError, WorkflowFiles};
use rutis::Ctx;
use rutis::host::CtxHost;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
const PREVIEW_BYTES: usize = 4 * 1024;
const PARAMETER_PREVIEW_BYTES: usize = 1024;
const ISSUE_PREVIEW_BYTES: usize = 1024;
const MAX_ISSUES: usize = 10;

pub struct Catalog {
    settings: Arc<Settings>,
    files: Arc<WorkflowFiles>,
    ctx: Ctx,
}

pub struct Loaded {
    pub document: WorkflowDocument,
    pub entries: Vec<DefinitionEntry>,
    pub revision: String,
}

impl Catalog {
    pub fn new(settings: Arc<Settings>, files: Arc<WorkflowFiles>, ctx: Ctx) -> Self {
        Self {
            settings,
            files,
            ctx,
        }
    }

    pub async fn load(&self, cwd: &str) -> Result<Loaded, CatalogError> {
        let snapshot = self
            .settings
            .read(
                "workflow",
                SettingsScope::User,
                &self.ctx.cancellation_token(),
            )
            .await
            .map_err(CatalogError::settings)?;
        let document: WorkflowDocument = serde_json::from_value(snapshot.document)
            .map_err(|error| CatalogError::source(error.to_string()))?;
        document.validate().map_err(CatalogError::settings)?;
        let mut entries = Vec::new();
        for (name, value) in &document.definitions {
            entries.push(DefinitionEntry::decode(
                name.clone(),
                DefinitionSource::User,
                None,
                true,
                value.clone(),
            ));
        }
        entries.extend(self.project(cwd, &document).await?);
        Ok(Loaded {
            document,
            entries,
            revision: snapshot.revision,
        })
    }

    async fn project(
        &self,
        cwd: &str,
        document: &WorkflowDocument,
    ) -> Result<Vec<DefinitionEntry>, CatalogError> {
        let root = WorkflowRoot::Project {
            project: PathBuf::from(cwd),
        };
        let files = match self
            .files
            .list(&self.ctx, WorkflowDirectoryRequest { root: root.clone() })
            .await
        {
            Ok(files) => files,
            Err(WorkflowFilesError::NotFound { .. }) => return Ok(Vec::new()),
            Err(error) => return Err(CatalogError::source(error.to_string())),
        };
        let enabled = document.project_enabled.get(cwd);
        let mut entries = Vec::new();
        for WorkflowFileEntry { name, kind } in files {
            if !name.ends_with(".yaml") {
                continue;
            }
            let Some(stem) = name.strip_suffix(".yaml") else {
                continue;
            };
            let stem = stem.to_string();
            let enabled = enabled
                .and_then(|files| files.get(&stem))
                .copied()
                .unwrap_or(false);
            if !is_identity(&stem) || kind != EntryKind::File {
                entries.push(DefinitionEntry {
                    name: stem,
                    source: DefinitionSource::Project,
                    package_id: None,
                    enabled,
                    definition: None,
                    issues: vec!["A definition must be a regular file named <name>.yaml".into()],
                });
                continue;
            }
            let bytes = match self
                .files
                .read(
                    &self.ctx,
                    WorkflowReadRequest {
                        root: root.clone(),
                        path: name,
                    },
                )
                .await
            {
                Ok(bytes) => bytes,
                Err(WorkflowFilesError::InvalidData { message })
                | Err(WorkflowFilesError::NotFound { message }) => {
                    entries.push(DefinitionEntry {
                        name: stem,
                        source: DefinitionSource::Project,
                        package_id: None,
                        enabled,
                        definition: None,
                        issues: vec![message],
                    });
                    continue;
                }
                Err(error) => return Err(CatalogError::source(error.to_string())),
            };
            match Definition::decode_yaml_unchecked(&bytes) {
                Ok(definition) => {
                    let mut issues = definition.issues();
                    if definition.name != stem {
                        issues.push(format!("Document name must match {stem}"));
                    }
                    entries.push(DefinitionEntry {
                        name: stem,
                        source: DefinitionSource::Project,
                        package_id: None,
                        enabled,
                        definition: Some(definition),
                        issues,
                    });
                }
                Err(error) => entries.push(DefinitionEntry {
                    name: stem,
                    source: DefinitionSource::Project,
                    package_id: None,
                    enabled,
                    definition: None,
                    issues: vec![error.message().to_string()],
                }),
            }
        }
        Ok(entries)
    }

    pub fn select<'a>(
        &self,
        loaded: &'a Loaded,
        name: &str,
        source: Option<DefinitionSource>,
    ) -> Result<&'a Definition, DefinitionError> {
        self.select_entry(loaded, name, source).map(|entry| {
            entry
                .definition
                .as_ref()
                .expect("valid entry has a definition")
        })
    }

    pub fn select_entry<'a>(
        &self,
        loaded: &'a Loaded,
        name: &str,
        source: Option<DefinitionSource>,
    ) -> Result<&'a DefinitionEntry, DefinitionError> {
        let sources = match source {
            Some(source) => vec![source],
            None => vec![
                DefinitionSource::Project,
                DefinitionSource::User,
                DefinitionSource::Plugin,
            ],
        };
        for source in sources {
            let Some(entry) = loaded
                .entries
                .iter()
                .find(|entry| entry.name == name && entry.source == source && entry.enabled)
            else {
                continue;
            };
            if !entry.valid() {
                return Err(DefinitionError::InvalidDefinition(format!(
                    "definition {name} is invalid: {}",
                    entry.issues.join("; ")
                )));
            }
            return Ok(entry);
        }
        Err(DefinitionError::InvalidDefinition(format!(
            "definition_not_found: {name}"
        )))
    }

    /// Saves one definition. A user save replaces the entry in the user
    /// document; a project save writes `<cwd>/.dimcode/workflows/<name>.yaml`.
    pub async fn save(&self, request: SaveRequest) -> Result<String, CatalogError> {
        let definition = match (request.source, &request.document) {
            (DefinitionSource::Project, Value::String(text)) => {
                Definition::decode_yaml(text.as_bytes()).map_err(CatalogError::definition)?
            }
            (_, document) => {
                Definition::decode_value(document.clone()).map_err(CatalogError::definition)?
            }
        };
        let issues = definition.issues();
        if !issues.is_empty() {
            return Err(CatalogError::definition(
                DefinitionError::InvalidDefinition(issues.join("; ")),
            ));
        }
        match request.source {
            DefinitionSource::User => {
                let snapshot = self
                    .settings
                    .read(
                        "workflow",
                        SettingsScope::User,
                        &self.ctx.cancellation_token(),
                    )
                    .await
                    .map_err(CatalogError::settings)?;
                let mut document: WorkflowDocument = serde_json::from_value(snapshot.document)
                    .map_err(|error| CatalogError::source(error.to_string()))?;
                let value = serde_json::to_value(&definition)
                    .map_err(|error| CatalogError::source(error.to_string()))?;
                document.definitions.insert(definition.name.clone(), value);
                let bytes = serde_json::to_vec(&document)
                    .map_err(|error| CatalogError::source(error.to_string()))?;
                if bytes.len() > PAYLOAD_BYTES {
                    return Err(CatalogError::definition(
                        DefinitionError::InvalidDefinition(
                            "user definitions exceed the 8 MiB payload".into(),
                        ),
                    ));
                }
                let expected = request
                    .expected_revision
                    .as_deref()
                    .unwrap_or(&snapshot.revision);
                let value = serde_json::to_value(&document)
                    .map_err(|error| CatalogError::source(error.to_string()))?;
                self.settings
                    .update(
                        "workflow",
                        SettingsScope::User,
                        expected,
                        value,
                        &self.ctx.cancellation_token(),
                    )
                    .await
                    .map_err(CatalogError::settings)?;
            }
            DefinitionSource::Project => {
                let cwd = request.cwd.ok_or_else(|| {
                    CatalogError::definition(DefinitionError::InvalidDefinition(
                        "project save requires cwd".into(),
                    ))
                })?;
                let root = WorkflowRoot::Project {
                    project: PathBuf::from(&cwd),
                };
                let value = serde_json::to_value(&definition)
                    .map_err(|error| CatalogError::source(error.to_string()))?;
                let text = yaml(&value).into_bytes();
                if text.len() > 8 * 1024 * 1024 {
                    return Err(CatalogError::definition(
                        DefinitionError::InvalidDefinition("definition file exceeds 8 MiB".into()),
                    ));
                }
                self.files
                    .create_directory(&self.ctx, WorkflowDirectoryRequest { root: root.clone() })
                    .await
                    .map_err(|error| CatalogError::source(error.to_string()))?;
                self.files
                    .replace(
                        &self.ctx,
                        WorkflowReplaceRequest {
                            root,
                            path: format!("{}.yaml", definition.name),
                            bytes: text.into(),
                        },
                    )
                    .await
                    .map_err(|error| CatalogError::source(error.to_string()))?;
            }
            DefinitionSource::Plugin => {
                return Err(CatalogError::definition(
                    DefinitionError::InvalidDefinition("package definitions are read-only".into()),
                ));
            }
        }
        Ok(definition.name)
    }
}

pub struct SaveRequest {
    pub source: DefinitionSource,
    pub expected_revision: Option<String>,
    pub cwd: Option<String>,
    pub document: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct CatalogError {
    pub code: &'static str,
    pub message: String,
}

impl CatalogError {
    pub fn source(message: impl Into<String>) -> Self {
        Self {
            code: "definition_source_failed",
            message: message.into(),
        }
    }

    pub fn definition(error: DefinitionError) -> Self {
        Self {
            code: error.code(),
            message: crate::definition::bounded_message(error.message().to_string()),
        }
    }

    fn settings(error: SettingsError) -> Self {
        match error {
            SettingsError::Conflict => Self {
                code: "conflict",
                message: error.to_string(),
            },
            SettingsError::Invalid(_)
            | SettingsError::Document(_)
            | SettingsError::DocumentShape { .. } => Self {
                code: "invalid_data",
                message: error.to_string(),
            },
            error => Self::source(error.to_string()),
        }
    }
}

/// The `list` reply both faces share (A.2): field previews, entries while
/// their serialized payload fits, and `truncated` when later entries are
/// omitted for the frame bound.
pub fn listing(entries: &[DefinitionEntry], enabled_only: bool) -> Value {
    let mut definitions = Vec::new();
    let mut truncated = false;
    let mut bytes = serde_json::to_vec(&json!({"definitions": [], "truncated": false}))
        .map(|value| value.len())
        .unwrap_or(0);
    for entry in entries {
        if enabled_only && !entry.enabled {
            continue;
        }
        let value = visible(entry);
        let size = serde_json::to_vec(&value)
            .map(|value| value.len())
            .unwrap_or(0);
        if bytes.saturating_add(size).saturating_add(64) > PAYLOAD_BYTES {
            truncated = true;
            break;
        }
        bytes = bytes.saturating_add(size).saturating_add(1);
        definitions.push(value);
    }
    json!({"definitions": definitions, "truncated": truncated})
}

pub fn visible(entry: &DefinitionEntry) -> Value {
    let mut value = Map::new();
    value.insert("name".into(), json!(entry.name));
    value.insert("source".into(), json!(entry.source.name()));
    value.insert("enabled".into(), json!(entry.enabled));
    if let Some(package) = &entry.package_id {
        value.insert("package_id".into(), json!(package));
    }
    if let Some(definition) = &entry.definition {
        value.insert(
            "description".into(),
            json!(preview(&definition.description, PREVIEW_BYTES)),
        );
        value.insert(
            "parameters".into(),
            Value::Array(
                definition
                    .parameters
                    .iter()
                    .map(|parameter| {
                        let mut item = Map::new();
                        item.insert("name".into(), json!(parameter.name));
                        if let Some(required) = parameter.required {
                            item.insert("required".into(), json!(required));
                        }
                        if let Some(description) = &parameter.description {
                            item.insert(
                                "description".into(),
                                json!(preview(description, PARAMETER_PREVIEW_BYTES)),
                            );
                        }
                        if let Some(default) = &parameter.default {
                            let text = serde_json::to_string(default).unwrap_or_default();
                            item.insert(
                                "default".into(),
                                json!(preview(&text, PARAMETER_PREVIEW_BYTES)),
                            );
                        }
                        Value::Object(item)
                    })
                    .collect(),
            ),
        );
    }
    value.insert("valid".into(), json!(entry.valid()));
    value.insert(
        "issues".into(),
        Value::Array(
            entry
                .issues
                .iter()
                .take(MAX_ISSUES)
                .map(|issue| json!(preview(issue, ISSUE_PREVIEW_BYTES)))
                .collect(),
        ),
    );
    value.insert("issue_count".into(), json!(entry.issues.len()));
    Value::Object(value)
}

fn preview(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit.saturating_sub(8);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn yaml(value: &Value) -> String {
    let mut output = String::new();
    write_yaml(value, 0, &mut output);
    output
}

fn write_yaml(value: &Value, indent: usize, output: &mut String) {
    match value {
        Value::Object(fields) if !fields.is_empty() => {
            for (key, value) in fields {
                output.push_str(&"  ".repeat(indent));
                output.push_str(&serde_json::to_string(key).unwrap_or_else(|_| "key".into()));
                output.push(':');
                write_child(value, indent, output);
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for item in items {
                output.push_str(&"  ".repeat(indent));
                output.push('-');
                write_child(item, indent, output);
            }
        }
        other => {
            output.push_str(&"  ".repeat(indent));
            output.push_str(&scalar(other));
            output.push('\n');
        }
    }
}

fn write_child(value: &Value, indent: usize, output: &mut String) {
    match value {
        Value::Object(fields) if fields.is_empty() => output.push_str(" {}\n"),
        Value::Array(items) if items.is_empty() => output.push_str(" []\n"),
        Value::Object(_) | Value::Array(_) => {
            output.push('\n');
            write_yaml(value, indent + 1, output);
        }
        other => {
            output.push(' ');
            output.push_str(&scalar(other));
            output.push('\n');
        }
    }
}

fn scalar(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".into())
}

fn is_identity(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::DefinitionEntry;
    use serde_json::json;

    fn entry(valid: bool) -> DefinitionEntry {
        DefinitionEntry::decode(
            "review".into(),
            DefinitionSource::User,
            None,
            true,
            json!({
                "schema": "dim.workflow/v1",
                "name": "review",
                "description": "review",
                "steps": [{"stage": {"id": "analyze", "prompt": if valid { "Analyze" } else { "{{params.missing}}" }}}]
            }),
        )
    }

    #[test]
    fn listing_keeps_invalid_entries_visible() {
        let listing = listing(&[entry(true), entry(false)], false);
        let definitions = listing["definitions"].as_array().unwrap();
        assert_eq!(definitions.len(), 2);
        assert_eq!(definitions[0]["valid"], json!(true));
        assert_eq!(definitions[1]["valid"], json!(false));
        assert_eq!(definitions[1]["issue_count"], json!(1));
    }

    #[test]
    fn enabled_only_omits_disabled_entries() {
        let mut disabled = entry(true);
        disabled.enabled = false;
        let listing = listing(&[entry(true), disabled], true);
        assert_eq!(listing["definitions"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn project_yaml_round_trips() {
        let definition = crate::definition::Definition::decode_json(
            br#"{"schema":"dim.workflow/v1","name":"review","description":"d","steps":[{"stage":{"id":"s","prompt":"p"}}]}"#,
        )
        .unwrap();
        let value = serde_json::to_value(&definition).unwrap();
        let text = yaml(&value);
        assert_eq!(
            crate::definition::Definition::decode_yaml(text.as_bytes()).unwrap(),
            definition
        );
    }

    #[test]
    fn previews_are_utf8_boundaries() {
        let text = "a".repeat(10);
        assert_eq!(preview(&text, 20), text);
        let text = "é".repeat(10);
        let cut = preview(&text, 5);
        assert!(cut.is_char_boundary(cut.len() - '…'.len_utf8()));
        assert!(cut.ends_with('…'));
    }
}
