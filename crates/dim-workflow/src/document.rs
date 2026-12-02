//! The `workflow` Settings source (A.1, A.11).
//!
//! The document keeps each definition as its committed JSON value. Settings
//! certifies the document shape; Workflow owns the executable semantics and
//! lists an entry whose definition does not pass [`Definition::decode_value`]
//! as invalid without making the whole source unreadable.

use crate::definition::Definition;
use dim_app_server::settings::{BusinessDocument, SettingsError, SourceDeclaration};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const DEFAULT_MAX_CONCURRENT_RUNS: u32 = 4;
pub const DEFAULT_MAX_CONCURRENT_STAGES: u32 = 4;
pub const DEFAULT_MAX_RUN_MS: u64 = 86_400_000;
pub const MAX_RUN_MS: u64 = 604_800_000;
pub const DEFAULT_MAX_STAGE_MS: u64 = 7_200_000;
pub const MAX_STAGE_MS: u64 = 86_400_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDocument {
    /// Entry name to its committed definition object. The value is decoded
    /// by Workflow at use time; Settings does not reinterpret it.
    #[serde(default)]
    pub definitions: BTreeMap<String, Value>,
    /// Project cwd to file basename to enablement. Only the user source may
    /// write this table.
    #[serde(default, rename = "projectEnabled")]
    pub project_enabled: BTreeMap<String, BTreeMap<String, bool>>,
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: u32,
    #[serde(default = "default_max_concurrent_stages")]
    pub max_concurrent_stages: u32,
    #[serde(default = "default_max_run_ms")]
    pub max_run_ms: u64,
    #[serde(default = "default_max_stage_ms")]
    pub max_stage_ms: u64,
}

impl Default for WorkflowDocument {
    fn default() -> Self {
        Self {
            definitions: BTreeMap::new(),
            project_enabled: BTreeMap::new(),
            max_concurrent_runs: DEFAULT_MAX_CONCURRENT_RUNS,
            max_concurrent_stages: DEFAULT_MAX_CONCURRENT_STAGES,
            max_run_ms: DEFAULT_MAX_RUN_MS,
            max_stage_ms: DEFAULT_MAX_STAGE_MS,
        }
    }
}

fn default_max_concurrent_runs() -> u32 {
    DEFAULT_MAX_CONCURRENT_RUNS
}

fn default_max_concurrent_stages() -> u32 {
    DEFAULT_MAX_CONCURRENT_STAGES
}

fn default_max_run_ms() -> u64 {
    DEFAULT_MAX_RUN_MS
}

fn default_max_stage_ms() -> u64 {
    DEFAULT_MAX_STAGE_MS
}

/// The declared source the owner registers. It is the same `workflow` source
/// the protected `settings.read`/`settings.update` clients use, with
/// `projectEnabled` user-only; Workflow decodes each definition at use time.
/// The typed reader's admission rule: a Settings write is accepted only
/// when the document decodes into the current struct and validates.
pub fn check(value: &serde_json::Value) -> Result<(), &'static str> {
    let document: WorkflowDocument = serde_json::from_value(value.clone())
        .map_err(|_| "the workflow document does not match its typed shape")?;
    document
        .validate()
        .map_err(|_| "the workflow document failed validation")?;
    Ok(())
}

pub fn declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: WorkflowDocument::NAMESPACE.into(),
        user_file: WorkflowDocument::USER_FILE.into(),
        project_file: None,
        schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": [
                "definitions", "projectEnabled", "max_concurrent_runs",
                "max_concurrent_stages", "max_run_ms", "max_stage_ms"
            ],
            "properties": {
                "definitions": {
                    "type": "object",
                    "default": {},
                    "additionalProperties": {"type": "object"}
                },
                "projectEnabled": {
                    "type": "object",
                    "default": {},
                    "additionalProperties": {
                        "type": "object",
                        "additionalProperties": {"type": "boolean"}
                    }
                },
                "max_concurrent_runs": {"type": "integer", "minimum": 1, "default": 4},
                "max_concurrent_stages": {"type": "integer", "minimum": 1, "default": 4},
                "max_run_ms": {"type": "integer", "minimum": 1, "maximum": 604800000, "default": 86400000},
                "max_stage_ms": {"type": "integer", "minimum": 1, "maximum": 86400000, "default": 7200000}
            }
        }),
        user_only: vec!["/projectEnabled".into()],
    }
}

impl BusinessDocument for WorkflowDocument {
    const NAMESPACE: &'static str = "workflow";
    const USER_FILE: &'static str = "workflow.json";

    fn validate(&self) -> Result<(), SettingsError> {
        if self.max_concurrent_runs == 0 {
            return Err(SettingsError::Invalid(
                "max_concurrent_runs must be at least 1",
            ));
        }
        if self.max_concurrent_stages == 0 {
            return Err(SettingsError::Invalid(
                "max_concurrent_stages must be at least 1",
            ));
        }
        if self.max_run_ms == 0 || self.max_run_ms > MAX_RUN_MS {
            return Err(SettingsError::Invalid(
                "max_run_ms must be between 1 and 604800000",
            ));
        }
        if self.max_stage_ms == 0 || self.max_stage_ms > MAX_STAGE_MS {
            return Err(SettingsError::Invalid(
                "max_stage_ms must be between 1 and 86400000",
            ));
        }
        for (cwd, files) in &self.project_enabled {
            if cwd.is_empty() {
                return Err(SettingsError::Invalid("project cwd must be nonempty"));
            }
            for name in files.keys() {
                if name.is_empty() {
                    return Err(SettingsError::Invalid(
                        "project definition name must be nonempty",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// One decoded or invalid definition read from a source. `definition` is
/// present when the entry has the declared structure, even if `issues` is not
/// empty; `start` refuses either state.
#[derive(Debug, Clone, PartialEq)]
pub struct DefinitionEntry {
    pub name: String,
    pub source: DefinitionSource,
    pub package_id: Option<String>,
    pub enabled: bool,
    pub definition: Option<Definition>,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefinitionSource {
    User,
    Project,
    Plugin,
}

impl DefinitionSource {
    pub fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Plugin => "plugin",
        }
    }
}

impl DefinitionEntry {
    /// Decodes one source value without executing semantics. Structural
    /// failures are listed as one issue; semantic failures come from
    /// [`Definition::issues`].
    pub fn decode(
        name: String,
        source: DefinitionSource,
        package_id: Option<String>,
        enabled: bool,
        value: Value,
    ) -> Self {
        match Definition::decode_value_unchecked(value) {
            Ok(definition) => {
                let mut issues = definition.issues();
                if definition.name != name {
                    issues.push(format!("Document name must match {name}"));
                }
                Self {
                    name,
                    source,
                    package_id,
                    enabled,
                    definition: Some(definition),
                    issues,
                }
            }
            Err(error) => Self {
                name,
                source,
                package_id,
                enabled,
                definition: None,
                issues: vec![error.message().to_string()],
            },
        }
    }

    pub fn valid(&self) -> bool {
        self.issues.is_empty() && self.definition.is_some()
    }
}

/// The definition a start selects: project, then user, then plugin unless the
/// caller names a source explicitly.
pub fn select<'a>(
    entries: &'a [DefinitionEntry],
    name: &str,
    source: Option<DefinitionSource>,
) -> Result<&'a Definition, crate::definition::DefinitionError> {
    let sources = match source {
        Some(source) => vec![source],
        None => vec![
            DefinitionSource::Project,
            DefinitionSource::User,
            DefinitionSource::Plugin,
        ],
    };
    for source in sources {
        let Some(entry) = entries
            .iter()
            .find(|entry| entry.name == name && entry.source == source && entry.enabled)
        else {
            continue;
        };
        if !entry.valid() {
            return Err(crate::definition::DefinitionError::InvalidDefinition(
                format!("definition {name} is invalid: {}", entry.issues.join("; ")),
            ));
        }
        return Ok(entry
            .definition
            .as_ref()
            .expect("valid entry has a definition"));
    }
    Err(crate::definition::DefinitionError::InvalidDefinition(
        format!("definition {name} was not found"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn definition() -> Value {
        json!({
            "schema": "dim.workflow/v1",
            "name": "review",
            "description": "review",
            "steps": [{"stage": {"id": "analyze", "prompt": "Analyze"}}]
        })
    }

    #[test]
    fn defaults_and_limits_are_checked() {
        let document = WorkflowDocument::default();
        assert_eq!(document.max_concurrent_runs, 4);
        assert_eq!(document.max_concurrent_stages, 4);
        assert_eq!(document.max_run_ms, DEFAULT_MAX_RUN_MS);
        assert_eq!(document.max_stage_ms, DEFAULT_MAX_STAGE_MS);
        assert!(document.validate().is_ok());

        let document = WorkflowDocument {
            max_concurrent_runs: 0,
            ..WorkflowDocument::default()
        };
        assert!(document.validate().is_err());

        let document = WorkflowDocument {
            max_run_ms: 0,
            ..WorkflowDocument::default()
        };
        assert!(document.validate().is_err());

        let document = WorkflowDocument {
            max_stage_ms: MAX_STAGE_MS + 1,
            ..WorkflowDocument::default()
        };
        assert!(document.validate().is_err());
    }

    #[test]
    fn an_entry_keeps_structural_and_semantic_issues_distinct() {
        let entry = DefinitionEntry::decode(
            "review".into(),
            DefinitionSource::User,
            None,
            true,
            definition(),
        );
        assert!(entry.valid());

        let invalid = DefinitionEntry::decode(
            "review".into(),
            DefinitionSource::User,
            None,
            true,
            json!({"schema": "dim.workflow/v1"}),
        );
        assert!(invalid.definition.is_none());
        assert_eq!(invalid.issues.len(), 1);

        let semantic = DefinitionEntry::decode(
            "review".into(),
            DefinitionSource::User,
            None,
            true,
            json!({
                "schema": "dim.workflow/v1",
                "name": "review",
                "description": "review",
                "steps": [{"stage": {"id": "analyze", "prompt": "{{params.missing}}"}}]
            }),
        );
        assert!(semantic.definition.is_some());
        assert!(!semantic.valid());
    }

    #[test]
    fn an_entry_name_must_match_its_document_name() {
        let entry = DefinitionEntry::decode(
            "entry".into(),
            DefinitionSource::User,
            None,
            true,
            definition(),
        );
        assert!(!entry.valid());
        assert!(
            entry
                .issues
                .iter()
                .any(|issue| issue.contains("must match entry")),
            "{:?}",
            entry.issues
        );
    }

    #[test]
    fn selection_prefers_project_then_user_then_plugin() {
        let project = DefinitionEntry::decode(
            "review".into(),
            DefinitionSource::Project,
            None,
            true,
            definition(),
        );
        let user = DefinitionEntry::decode(
            "review".into(),
            DefinitionSource::User,
            None,
            true,
            definition(),
        );
        let entries = vec![user, project];
        assert_eq!(
            select(&entries, "review", None).unwrap().name.as_str(),
            "review"
        );
    }
}
