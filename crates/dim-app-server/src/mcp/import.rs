use super::config::{
    self, ENTRY_MEMBERS, McpEntryError, McpSecretEntry, McpServerSettings, McpSettings,
    OAUTH_MEMBERS, RemoteTransport,
};
use super::{McpError, Result, discovery};
use crate::protocol::optional_non_null;
use crate::settings::SettingsError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub(crate) const MAX_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;

pub(crate) const MAX_ENTRIES: usize = 1_000;

const MAX_REPORTED_FIELDS: usize = 32;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ImportResolution {
    pub id: String,
    pub action: ImportAction,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub new_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ImportAction {
    Import,
    Skip,
    Replace,
    Rename,
}

pub(crate) fn parse_document(text: &str) -> Result<McpSettings> {
    if text.len() > MAX_DOCUMENT_BYTES {
        return Err(SettingsError::Document(format!(
            "MCP import document exceeds {MAX_DOCUMENT_BYTES} bytes"
        ))
        .into());
    }
    let document = McpSettings::from_file(text.as_bytes())?;
    if document.raw_entries().len() > MAX_ENTRIES {
        return Err(SettingsError::Document(format!(
            "MCP import document exceeds {MAX_ENTRIES} entries"
        ))
        .into());
    }
    Ok(document)
}

pub(crate) fn check_resolutions(
    document: &McpSettings,
    resolutions: &[ImportResolution],
) -> std::result::Result<BTreeMap<String, ImportResolution>, String> {
    let mut checked = BTreeMap::new();
    for resolution in resolutions {
        if resolution.id.trim().is_empty() {
            return Err("a resolution id is empty".to_owned());
        }
        if document.get(&resolution.id).is_none()
            && document.invalid_error(&resolution.id).is_none()
        {
            return Err(format!(
                "a resolution names {}, which the document does not contain",
                resolution.id
            ));
        }
        match resolution.action {
            ImportAction::Rename => {
                if resolution
                    .new_id
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
                {
                    return Err("a rename resolution requires a nonempty newId".to_owned());
                }
            }
            _ if resolution.new_id.is_some() => {
                return Err("only a rename resolution takes newId".to_owned());
            }
            _ => {}
        }
        if checked
            .insert(resolution.id.clone(), resolution.clone())
            .is_some()
        {
            return Err(format!("two resolutions name {}", resolution.id));
        }
    }
    Ok(checked)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportPreview {
    pub revision: String,
    pub entries: Vec<ImportEntryPreview>,
    pub unknown_top_level: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<discovery::Identity>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportEntryPreview {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<&'static str>,
    pub status: ImportStatus,
    pub changes: Vec<ImportField>,
    pub unsupported: Vec<ImportUnsupported>,
    pub omitted: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ImportStatus {
    Identical,
    Changed,
    Conflict,
    Invalid,
}

#[derive(Debug, Serialize)]
pub(crate) struct ImportField {
    pub field: String,
    pub kind: &'static str,
}

#[derive(Debug, Serialize)]
pub(crate) struct ImportUnsupported {
    pub field: String,
    pub effect: UnsupportedEffect,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum UnsupportedEffect {
    KeptUnused,
    Dropped,
}

pub(crate) fn preview(
    document: &McpSettings,
    target: &McpSettings,
    project: bool,
    overlays: &BTreeMap<String, McpSecretEntry>,
    revision: &str,
) -> ImportPreview {
    ImportPreview {
        revision: revision.to_owned(),
        entries: document
            .raw_entries()
            .keys()
            .map(|id| entry_preview(id, document, target, project, overlays))
            .collect(),
        unknown_top_level: document.extra.keys().cloned().collect(),
        source_revision: None,
        store: None,
    }
}

fn entry_preview(
    id: &str,
    document: &McpSettings,
    target: &McpSettings,
    project: bool,
    overlays: &BTreeMap<String, McpSecretEntry>,
) -> ImportEntryPreview {
    let (unsupported, omitted) = capped(unsupported(document, id));
    let mut preview = ImportEntryPreview {
        id: id.to_owned(),
        transport: document.get(id).map(transport),
        status: ImportStatus::Invalid,
        changes: Vec::new(),
        unsupported,
        omitted,
        error: document.invalid_error(id).map(error_without_id),
    };
    let Some(entry) = document.get(id) else {
        return preview;
    };
    let import = normalize(entry, project);
    let existing = target.get(id);
    let existing = match existing {
        Some(existing) => match resolved(existing, project, overlays.get(id)) {
            Ok(existing) => Some(existing),
            Err(error) => {
                preview.status = ImportStatus::Conflict;
                preview.error = Some(error.to_string());
                return preview;
            }
        },
        None => None,
    };
    preview.status = if target.invalid_error(id).is_some() {
        ImportStatus::Conflict
    } else {
        match &existing {
            Some(existing) if same_configuration(existing, &import) => ImportStatus::Identical,
            Some(_) => ImportStatus::Conflict,
            None => ImportStatus::Changed,
        }
    };
    let import = comparable(&import, project);
    let existing = existing.as_ref().map(|entry| comparable(entry, project));
    let (changes, omitted_changes) = capped(changed_fields(existing.as_ref(), &import));
    preview.changes = changes;
    preview.omitted += omitted_changes;
    preview
}

fn error_without_id(error: &McpEntryError) -> String {
    McpEntryError {
        id: String::new(),
        field: error.field.clone(),
        expected: error.expected.clone(),
    }
    .to_string()
}

fn resolved(
    entry: &McpServerSettings,
    project: bool,
    overlay: Option<&McpSecretEntry>,
) -> Result<McpServerSettings> {
    let mut entry = entry.clone();
    if project && let Some(overlay) = overlay {
        config::merge_secret(&mut entry, overlay)?;
    }
    Ok(entry)
}

fn comparable(entry: &McpServerSettings, project: bool) -> McpServerSettings {
    let mut entry = entry.clone();
    if project {
        set_enabled(&mut entry, None);
    }
    entry
}

fn capped<T>(mut fields: Vec<T>) -> (Vec<T>, usize) {
    let omitted = fields.len().saturating_sub(MAX_REPORTED_FIELDS);
    fields.truncate(MAX_REPORTED_FIELDS);
    (fields, omitted)
}

pub(crate) fn plan(
    document: &McpSettings,
    target: &McpSettings,
    project: bool,
    overlays: &BTreeMap<String, McpSecretEntry>,
    resolutions: &BTreeMap<String, ImportResolution>,
) -> Result<BTreeMap<String, McpServerSettings>> {
    let mut planned = BTreeMap::new();
    for (id, resolution) in resolutions {
        if resolution.action == ImportAction::Skip {
            continue;
        }
        let Some(entry) = document.get(id) else {
            return Err(import_conflict(id, "the entry does not decode"));
        };
        let import = normalize(entry, project);
        let destination = match resolution.action {
            ImportAction::Skip => unreachable!("a skip resolution continues above"),
            ImportAction::Import => {
                if let Some(existing) = target.get(id) {
                    let same = resolved(existing, project, overlays.get(id))
                        .is_ok_and(|existing| same_configuration(&existing, &import));
                    if same {
                        continue;
                    }
                    return Err(import_conflict(
                        id,
                        "the target source holds this id with a different configuration; replace or rename it",
                    ));
                }
                if target.invalid_error(id).is_some() {
                    return Err(import_conflict(
                        id,
                        "the target source holds this id as an entry that does not decode; replace or rename it",
                    ));
                }
                id.clone()
            }
            ImportAction::Replace => {
                if target.get(id).is_none() && target.invalid_error(id).is_none() {
                    return Err(import_conflict(
                        id,
                        "the target source does not hold this id",
                    ));
                }
                id.clone()
            }
            ImportAction::Rename => {
                let Some(new_id) = resolution.new_id.as_deref() else {
                    return Err(import_conflict(id, "the rename has no new id"));
                };
                if new_id.trim().is_empty() {
                    return Err(import_conflict(id, "the rename has an empty new id"));
                }
                if target.contains(new_id)
                    || target.invalid_error(new_id).is_some()
                    || planned.contains_key(new_id)
                {
                    return Err(import_conflict(id, "the new id is already taken"));
                }
                new_id.to_owned()
            }
        };
        if planned.insert(destination, import).is_some() {
            return Err(import_conflict(id, "two entries would write one id"));
        }
    }
    Ok(planned)
}

fn import_conflict(id: &str, reason: &str) -> McpError {
    McpError::ImportConflict {
        id: id.to_owned(),
        reason: reason.to_owned(),
    }
}

fn transport(entry: &McpServerSettings) -> &'static str {
    match entry {
        McpServerSettings::Stdio { .. } => "stdio",
        McpServerSettings::Remote {
            kind: RemoteTransport::Http,
            ..
        } => "http",
        McpServerSettings::Remote {
            kind: RemoteTransport::Sse,
            ..
        } => "sse",
    }
}

fn normalize(entry: &McpServerSettings, project: bool) -> McpServerSettings {
    let mut entry = entry.clone();
    set_enabled(&mut entry, if project { None } else { Some(false) });
    entry
}

fn set_enabled(entry: &mut McpServerSettings, enabled: Option<bool>) {
    match entry {
        McpServerSettings::Stdio { enabled: field, .. }
        | McpServerSettings::Remote { enabled: field, .. } => *field = enabled,
    }
}

fn same_configuration(left: &McpServerSettings, right: &McpServerSettings) -> bool {
    configuration(left) == configuration(right)
}

fn configuration(entry: &McpServerSettings) -> Map<String, Value> {
    let mut members = declared_members(entry);
    members.remove("enabled");
    members
}

fn declared_members(entry: &McpServerSettings) -> Map<String, Value> {
    let mut members = members(entry);
    members.retain(|name, _| declared(name));
    if let Some(Value::Object(oauth)) = members.get_mut("oauth") {
        oauth.retain(|name, _| OAUTH_MEMBERS.contains(&name.as_str()));
    }
    if members
        .get("oauth")
        .is_some_and(|oauth| oauth.as_object().is_some_and(Map::is_empty))
    {
        members.remove("oauth");
    }
    members
}

fn changed_fields(
    before: Option<&McpServerSettings>,
    after: &McpServerSettings,
) -> Vec<ImportField> {
    let before = before.map(declared_members).unwrap_or_default();
    let after = declared_members(after);
    let mut fields = BTreeMap::new();
    for (name, value) in &after {
        if declared(name) && before.get(name) != Some(value) {
            fields.insert(name.clone(), kind(value));
        }
    }
    for (name, value) in &before {
        if declared(name) && !after.contains_key(name) {
            fields.insert(name.clone(), kind(value));
        }
    }
    fields
        .into_iter()
        .map(|(field, kind)| ImportField { field, kind })
        .collect()
}

fn declared(name: &str) -> bool {
    ENTRY_MEMBERS.contains(&name)
}

fn members(entry: &McpServerSettings) -> Map<String, Value> {
    match serde_json::to_value(entry) {
        Ok(Value::Object(members)) => members,
        _ => Map::new(),
    }
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn unsupported(document: &McpSettings, id: &str) -> Vec<ImportUnsupported> {
    let Some(Value::Object(entry)) = document.raw_entries().get(id) else {
        return Vec::new();
    };
    let mut fields = BTreeMap::new();
    for name in entry
        .keys()
        .filter(|name| !ENTRY_MEMBERS.contains(&name.as_str()))
    {
        fields.insert(name.clone(), UnsupportedEffect::KeptUnused);
    }
    if let Some(Value::Object(oauth)) = entry.get("oauth") {
        for name in oauth
            .keys()
            .filter(|name| !OAUTH_MEMBERS.contains(&name.as_str()))
        {
            fields.insert(format!("oauth.{name}"), UnsupportedEffect::KeptUnused);
        }
    }
    if let Some(Value::Object(auth)) = entry.get("auth") {
        for name in auth
            .keys()
            .filter(|name| !matches!(name.as_str(), "type" | "token"))
        {
            fields.insert(format!("auth.{name}"), UnsupportedEffect::Dropped);
        }
    }
    fields
        .into_iter()
        .map(|(field, effect)| ImportUnsupported { field, effect })
        .collect()
}

#[cfg(feature = "testing")]
pub mod testing {
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    type Hold = (String, oneshot::Sender<()>, oneshot::Receiver<()>);
    static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

    pub struct HeldImport {
        pub arrived: oneshot::Receiver<()>,
        _release: oneshot::Sender<()>,
    }

    pub fn hold_import(workspace: &str) -> HeldImport {
        let (arrive, arrived) = oneshot::channel();
        let (release, released) = oneshot::channel();
        HOLDS
            .lock()
            .unwrap()
            .push((workspace.to_owned(), arrive, released));
        HeldImport {
            arrived,
            _release: release,
        }
    }

    pub(crate) async fn pause(workspace: &str) {
        let hold = {
            let mut holds = HOLDS.lock().unwrap();
            let index = holds.iter().position(|(held, ..)| held == workspace);
            index.map(|index| holds.swap_remove(index))
        };
        if let Some((_, arrive, released)) = hold {
            let _ = arrive.send(());
            let _ = released.await;
        }
    }
}
