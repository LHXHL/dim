use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Groups;
use crate::client::Client;
use crate::client::mcp::{Auth, Catalog, Resolved, Server, resolve};
use crate::model::session::{
    ActionKind, EntryDocument, EntryState, ManagementAction, ManagementDetail, ManagementEntry,
    ManagementView, RemoveVerb,
};
use crate::sanitize::safe_line;
use crate::ui::i18n::{t, tf};

const PLUGIN: &str = "plugin MCP entries change through their plugin";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Editable {
    #[serde(default)]
    pub revision: Option<String>,
    pub configuration: Value,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Configuration {
    Stdio {
        command: String,
        #[serde(rename = "argsCount")]
        args_count: u64,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(rename = "envNames")]
        env_names: Vec<String>,
        #[serde(default)]
        timeout: Option<u64>,
        #[serde(rename = "referencedVariables", default)]
        referenced_variables: Vec<String>,
        #[serde(rename = "unsetVariables", default)]
        unset_variables: Vec<String>,
    },
    Http(Remote),
    Sse(Remote),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Remote {
    endpoint: String,
    header_names: Vec<String>,
    auth_configured: bool,
    oauth_configured: bool,
    #[serde(default)]
    oauth: Option<OAuthView>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    referenced_variables: Vec<String>,
    #[serde(default)]
    unset_variables: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthView {
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    callback_port: Option<u16>,
    #[serde(default)]
    scopes: Option<String>,
    #[serde(default)]
    metadata_configured: bool,
}

impl Configuration {
    fn decode(configuration: &Value) -> Result<Self, String> {
        serde_json::from_value(configuration.clone())
            .map_err(|error| format!("mcp.configuration: {error}"))
    }

    fn transport(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::Http(_) => "http",
            Self::Sse(_) => "sse",
        }
    }

    fn lines(&self) -> Vec<String> {
        let mut lines = match self {
            Self::Stdio {
                command,
                args_count,
                cwd,
                env_names,
                ..
            } => vec![
                tf("Executable: {command}", &[("command", &safe_line(command))]),
                tf(
                    "Stored arguments (hidden): {count}",
                    &[("count", &args_count.to_string())],
                ),
                tf(
                    "Working directory: {cwd}",
                    &[("cwd", &cwd.as_deref().map_or("—".to_owned(), safe_line))],
                ),
                tf(
                    "Environment names: {names}",
                    &[("names", &names(env_names))],
                ),
            ],
            Self::Http(remote) | Self::Sse(remote) => {
                let oauth = match &remote.oauth {
                    Some(oauth) if oauth.client_id.is_some() => tf(
                        "OAuth: configured (client ID {id})",
                        &[(
                            "id",
                            &safe_line(oauth.client_id.as_deref().unwrap_or_default()),
                        )],
                    ),
                    Some(_) => t("OAuth: configured").to_owned(),
                    None if remote.oauth_configured => t("OAuth: configured").to_owned(),
                    None => t("OAuth: not configured").to_owned(),
                };
                let metadata = remote
                    .oauth
                    .as_ref()
                    .is_some_and(|oauth| oauth.metadata_configured);
                vec![
                    tf(
                        "Endpoint: {endpoint}",
                        &[("endpoint", &safe_line(&remote.endpoint))],
                    ),
                    tf(
                        "Header names: {names}",
                        &[("names", &names(&remote.header_names))],
                    ),
                    tf(
                        "Bearer token: {state}",
                        &[(
                            "state",
                            t(if remote.auth_configured {
                                "configured"
                            } else {
                                "none"
                            }),
                        )],
                    ),
                    oauth,
                    tf(
                        "Metadata URL: {state}",
                        &[("state", t(if metadata { "configured" } else { "none" }))],
                    ),
                ]
            }
        };
        let (referenced, unset, timeout) = match self {
            Self::Stdio {
                referenced_variables,
                unset_variables,
                timeout,
                ..
            } => (referenced_variables, unset_variables, timeout),
            Self::Http(remote) | Self::Sse(remote) => (
                &remote.referenced_variables,
                &remote.unset_variables,
                &remote.timeout,
            ),
        };
        if let Some(timeout) = timeout {
            lines.push(tf(
                "Tool call timeout: {millis} ms",
                &[("millis", &timeout.to_string())],
            ));
        }
        lines.push(tf("Variables: {names}", &[("names", &names(referenced))]));
        lines.push(tf("Unset variables: {names}", &[("names", &names(unset))]));
        lines
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Patch {
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    command: Option<String>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    args: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    cwd: Option<String>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    url: Option<String>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    env: Option<BTreeMap<String, Option<String>>>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    headers: Option<BTreeMap<String, Option<String>>>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    bearer: Option<BearerPatch>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    timeout: Option<Option<u64>>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    oauth: Option<OAuthPatch>,
}

fn non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum BearerPatch {
    Set { token: String },
    Remove,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum OAuthPatch {
    Set {
        #[serde(
            rename = "clientId",
            default,
            deserialize_with = "nullable",
            skip_serializing_if = "Option::is_none"
        )]
        client_id: Option<Option<String>>,
        #[serde(
            rename = "callbackPort",
            default,
            deserialize_with = "nullable",
            skip_serializing_if = "Option::is_none"
        )]
        callback_port: Option<Option<u16>>,
        #[serde(
            rename = "authServerMetadataUrl",
            default,
            deserialize_with = "nullable",
            skip_serializing_if = "Option::is_none"
        )]
        auth_server_metadata_url: Option<Option<String>>,
        #[serde(
            default,
            deserialize_with = "nullable",
            skip_serializing_if = "Option::is_none"
        )]
        scopes: Option<Option<String>>,
    },
    Remove,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewEntry {
    pub id: String,
    pub source: String,
    pub configuration: Value,
}

pub struct Enabled {
    pub source: String,
    pub id: String,
    pub enabled: bool,
    pub notes: Vec<String>,
}

impl Enabled {
    pub fn sentence(&self) -> String {
        tf(
            if self.enabled {
                "Enabled {id} ({source})."
            } else {
                "Disabled {id} ({source})."
            },
            &[
                ("id", &format!("{:?}", self.id)),
                ("source", &safe_line(&self.source)),
            ],
        )
    }

    pub fn note(&self) -> String {
        let mut text = self.sentence();
        for note in &self.notes {
            text.push(' ');
            text.push_str(note);
        }
        text
    }
}

pub async fn set_enabled(
    client: &mut Client,
    cwd: &str,
    id: &str,
    source: Option<&str>,
    enabled: bool,
) -> crate::Result<Enabled> {
    let withdraws_workspace = !enabled && source.is_none_or(|source| source == "project");
    let catalog: Catalog = match client.typed("mcp.catalog", json!({"cwd": cwd})).await {
        Ok(catalog) => catalog,
        Err(error)
            if withdraws_workspace && error.downcast_ref::<crate::client::RpcError>().is_some() =>
        {
            withdraw(client, cwd, id, String::new()).await?;
            return Ok(Enabled {
                source: "project".into(),
                id: id.into(),
                enabled: false,
                notes: vec![tf(
                    "The MCP catalog could not be read ({error}); withdrew this workspace's enablement of {id}. A user entry with this ID is unchanged.",
                    &[
                        ("error", &safe_line(&error.to_string())),
                        ("id", &format!("{id:?}")),
                    ],
                )],
            });
        }
        Err(error) => return Err(error),
    };
    let entry = match resolve(&catalog, id, source) {
        Ok(Some(entry)) => entry,
        Err(sources) => return Err(more_than_one(id, &sources).into()),
        Ok(None) if withdraws_workspace => {
            let Some(expected) = catalog.project_revision.clone() else {
                return Err(format!("No MCP server {id:?} in mcp list").into());
            };
            withdraw(client, cwd, id, expected).await?;
            return Ok(Enabled {
                source: "project".into(),
                id: id.to_owned(),
                enabled: false,
                notes: vec![tf(
                    "{id} is not in mcp list; withdrew any stored enablement of it in this workspace.",
                    &[("id", &format!("{id:?}"))],
                )],
            });
        }
        Ok(None) => {
            return Err(match source {
                Some(source) => unlisted(id, Some(source)),
                None => format!("No MCP server {id:?} in mcp list"),
            }
            .into());
        }
    };
    let source = match entry {
        Resolved::Server(server) => {
            if server.source == "plugin" {
                return Err(PLUGIN.into());
            }
            server.source
        }
        Resolved::Broken(entry) => return Err(entry.error.into()),
    };
    let expected = if source == "project" {
        catalog
            .project_revision
            .ok_or("Invalid mcp.catalog response")?
    } else {
        catalog.user_revision
    };
    client
        .rpc(
            "mcp.set_enabled",
            json!({"cwd":cwd,"id":id,"source":source,"expectedVersion":expected,"enabled":enabled}),
        )
        .await?;
    let mut notes = Vec::new();
    if enabled && source == "project" {
        notes.push(t("It runs this workspace's .mcp.json entry, including later edits to it, in active and new sessions.").to_owned());
    }
    Ok(Enabled {
        source,
        id: id.to_owned(),
        enabled,
        notes,
    })
}

async fn withdraw(client: &mut Client, cwd: &str, id: &str, expected: String) -> crate::Result<()> {
    client
        .rpc(
            "mcp.set_enabled",
            json!({"cwd":cwd,"id":id,"source":"project","expectedVersion":expected,"enabled":false}),
        )
        .await?;
    Ok(())
}

pub enum Failure {
    Conflict {
        message: String,
        catalog: Result<Box<Catalog>, String>,
    },
    ReadFailed {
        note: Option<String>,
        error: String,
    },
    Refused(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { message, catalog } => match catalog {
                Ok(_) => formatter.write_str(message),
                Err(error) => write!(formatter, "{message} {error}"),
            },
            Self::ReadFailed { error: message, .. } | Self::Refused(message) => {
                formatter.write_str(message)
            }
        }
    }
}

pub enum Answer {
    Area {
        catalog: Box<Catalog>,
        note: Option<String>,
    },
    Tools {
        id: String,
        tools: Vec<Tool>,
    },
    Detail(ManagementDetail),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportAction {
    Import,
    Skip,
    Replace,
    Rename,
}

impl ImportAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Skip => "skip",
            Self::Replace => "replace",
            Self::Rename => "rename",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportResolution {
    pub id: String,
    pub action: ImportAction,
    pub new_id: Option<String>,
}

impl ImportResolution {
    fn value(&self) -> Value {
        let mut value = json!({"id": self.id, "action": self.action.as_str()});
        if let Some(new_id) = &self.new_id {
            value["newId"] = json!(new_id);
        }
        value
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSource {
    pub id: String,
    pub client: String,
    pub scope: String,
    pub path: String,
    pub state: ImportSourceState,
    #[serde(default)]
    pub entries: Option<usize>,
    #[serde(default)]
    pub error: Option<String>,
}

impl ImportSource {
    pub fn detail(&self) -> String {
        match (&self.entries, &self.error) {
            (Some(entries), _) => entries.to_string(),
            (_, error) => error.clone().unwrap_or_else(|| "—".to_owned()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportSourceState {
    Ready,
    Absent,
    Unreadable,
    TooLarge,
    Malformed,
}

impl ImportSourceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Absent => "absent",
            Self::Unreadable => "unreadable",
            Self::TooLarge => "too-large",
            Self::Malformed => "malformed",
        }
    }
}

#[derive(Debug, Deserialize)]
struct ImportSources {
    sources: Vec<ImportSource>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub revision: String,
    pub entries: Vec<ImportEntryPreview>,
    #[serde(default)]
    pub unknown_top_level: Vec<String>,
    #[serde(default)]
    pub source_revision: Option<String>,
    #[serde(default)]
    pub store: Option<ImportSourceRef>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSourceRef {
    pub id: String,
    pub client: String,
    pub scope: String,
    pub path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportEntryPreview {
    pub id: String,
    #[serde(default)]
    pub transport: Option<String>,
    pub status: ImportStatus,
    #[serde(default)]
    pub changes: Vec<ImportField>,
    #[serde(default)]
    pub unsupported: Vec<ImportUnsupported>,
    #[serde(default)]
    pub omitted: usize,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportStatus {
    Identical,
    Changed,
    Conflict,
    Invalid,
}

impl ImportStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Identical => "identical",
            Self::Changed => "changed",
            Self::Conflict => "conflict",
            Self::Invalid => "invalid",
        }
    }

    pub fn imports(self) -> bool {
        matches!(self, Self::Identical | Self::Changed)
    }
}

#[derive(Debug, Deserialize)]
pub struct ImportField {
    pub field: String,
    pub kind: String,
}

#[derive(Debug, Deserialize)]
pub struct ImportUnsupported {
    pub field: String,
    pub effect: UnsupportedEffect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnsupportedEffect {
    KeptUnused,
    Dropped,
}

impl UnsupportedEffect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::KeptUnused => "kept-unused",
            Self::Dropped => "dropped",
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ImportApplied {
    pub revision: String,
}

pub async fn import_sources(client: &mut Client, cwd: &str) -> crate::Result<Vec<ImportSource>> {
    let reply: ImportSources = client
        .typed("mcp.import.sources", json!({"cwd": cwd}))
        .await?;
    Ok(reply.sources)
}

#[derive(Clone, Copy)]
pub enum ImportInput<'a> {
    Document(&'a str),
    Store(&'a str),
}

impl ImportInput<'_> {
    fn write(self, params: &mut Value) {
        match self {
            Self::Document(document) => params["document"] = json!(document),
            Self::Store(id) => params["from"] = json!(id),
        }
    }
}

pub async fn preview_import(
    client: &mut Client,
    cwd: &str,
    source: &str,
    input: ImportInput<'_>,
) -> crate::Result<ImportPreview> {
    let mut params = json!({"cwd": cwd, "source": source});
    input.write(&mut params);
    client.typed("mcp.import.preview", params).await
}

pub async fn apply_import(
    client: &mut Client,
    cwd: &str,
    source: &str,
    input: ImportInput<'_>,
    expected: &str,
    expected_source_revision: Option<String>,
    resolutions: &[ImportResolution],
) -> crate::Result<String> {
    let mut params = json!({
        "cwd": cwd,
        "source": source,
        "expectedVersion": expected,
        "resolutions": resolutions.iter().map(ImportResolution::value).collect::<Vec<_>>(),
    });
    input.write(&mut params);
    if let Some(revision) = expected_source_revision {
        params["expectedSourceRevision"] = json!(revision);
    }
    let applied: ImportApplied = client.typed("mcp.import.apply", params).await?;
    Ok(applied.revision)
}

pub fn import_failure(error: crate::Error) -> crate::Error {
    match crate::client::app_error(&error) {
        Some("mcp_settings_conflict") => t(
            "The MCP source changed since the preview; no entry was imported, and an entry it would have replaced may now be disabled. Preview again.",
        )
        .into(),
        Some("mcp_import_partial") => t(
            "The project entries were written and their withheld values were not; replace them again to retry.",
        )
        .into(),
        _ => error,
    }
}

pub async fn catalog(client: &mut Client, cwd: &str) -> Result<Catalog, String> {
    client
        .typed("mcp.catalog", json!({"cwd": cwd}))
        .await
        .map_err(|error| error.to_string())
}

pub async fn target(
    client: &mut Client,
    cwd: &str,
    id: &str,
    source: Option<&str>,
) -> Result<Server, String> {
    let catalog = catalog(client, cwd).await?;
    match resolve(&catalog, id, source) {
        Ok(Some(entry)) => entry.server(),
        Err(sources) => Err(more_than_one(id, &sources)),
        Ok(None) => Err(unlisted(id, source)),
    }
}

pub async fn target_params(
    client: &mut Client,
    cwd: &str,
    id: &str,
    source: Option<&str>,
) -> crate::Result<Value> {
    let server = target(client, cwd, id, source).await?;
    Ok(json!({"id": server.id, "source": server.source, "cwd": cwd}))
}

pub async fn editable(client: &mut Client, cwd: &str, server: &Server) -> Result<Editable, String> {
    client
        .typed(
            "mcp.configuration",
            json!({"cwd": cwd, "id": server.id, "source": server.source}),
        )
        .await
        .map_err(|error| error.to_string())
}

pub fn seed(configuration: &Value) -> Result<Value, String> {
    Ok(match Configuration::decode(configuration)? {
        Configuration::Stdio {
            command,
            cwd,
            timeout,
            ..
        } => {
            let mut document = json!({
                "command": command,
                "cwd": cwd.unwrap_or_default(),
                "env": {},
            });
            if let Some(timeout) = timeout {
                document["timeout"] = json!(timeout);
            }
            document
        }
        Configuration::Http(remote) | Configuration::Sse(remote) => {
            let mut document = json!({"headers": {}});
            if let Some(timeout) = remote.timeout {
                document["timeout"] = json!(timeout);
            }
            if let Some(oauth) = remote.oauth {
                let mut set = serde_json::Map::new();
                set.insert("action".into(), json!("set"));
                if let Some(client_id) = oauth.client_id {
                    set.insert("clientId".into(), json!(client_id));
                }
                if let Some(port) = oauth.callback_port {
                    set.insert("callbackPort".into(), json!(port));
                }
                if let Some(scopes) = oauth.scopes {
                    set.insert("scopes".into(), json!(scopes));
                }
                document["oauth"] = Value::Object(set);
            }
            document
        }
    })
}

#[derive(Clone, Copy)]
enum Conflict {
    Toggle,
    Edit,
    Add,
    Remove,
}

async fn refused(client: &mut Client, cwd: &str, error: &crate::Error, kind: Conflict) -> Failure {
    if crate::client::app_error(error) != Some("mcp_settings_conflict") {
        return Failure::Refused(error.to_string());
    }
    let message = match kind {
        Conflict::Toggle => {
            t("This entry's settings changed since they were read; nothing was written.")
        }
        Conflict::Edit => t("The MCP entry changed since it was read; nothing was written."),
        Conflict::Add => t("The MCP entries changed since they were read; nothing was written."),
        Conflict::Remove => t("The MCP entry changed since it was read; nothing was removed."),
    };
    Failure::Conflict {
        message: message.to_owned(),
        catalog: catalog(client, cwd).await.map(Box::new),
    }
}

fn more_than_one(id: &str, sources: &[String]) -> String {
    tf(
        "{id} is in more than one MCP source: {sources}. Name one with --source.",
        &[("id", &format!("{id:?}")), ("sources", &sources.join(", "))],
    )
}

fn unlisted(id: &str, source: Option<&str>) -> String {
    match source {
        Some(source) => tf(
            "No MCP server {id} is in source {source}.",
            &[
                ("id", &format!("{id:?}")),
                ("source", &format!("{source:?}")),
            ],
        ),
        None => t("No MCP server has that id.").to_owned(),
    }
}

const NO_SOURCE: &str =
    "The action names no MCP source; a row carries the source its owner reported.";

pub async fn apply(
    client: &mut Client,
    action: &ManagementAction,
    cwd: &str,
) -> Result<Answer, Failure> {
    perform(client, action, cwd, row_source(action)?).await
}

pub async fn apply_named(
    client: &mut Client,
    action: &ManagementAction,
    cwd: &str,
    source: Option<&str>,
) -> Result<Answer, Failure> {
    perform(client, action, cwd, source).await
}

fn row_source(action: &ManagementAction) -> Result<Option<&str>, Failure> {
    let source = match action {
        ManagementAction::Toggle { source, .. }
        | ManagementAction::Save { source, .. }
        | ManagementAction::Remove { source, .. }
        | ManagementAction::Run { source, .. }
        | ManagementAction::Inspect { source, .. } => source.as_deref(),
        ManagementAction::List | ManagementAction::Reload | ManagementAction::Add { .. } => {
            return Ok(None);
        }
    };
    source
        .map(Some)
        .ok_or_else(|| Failure::Refused(t(NO_SOURCE).to_owned()))
}

async fn perform(
    client: &mut Client,
    action: &ManagementAction,
    cwd: &str,
    source: Option<&str>,
) -> Result<Answer, Failure> {
    let mut note = None;
    match action {
        ManagementAction::List | ManagementAction::Reload => {}
        ManagementAction::Toggle { id, enabled, .. } => {
            match set_enabled(client, cwd, id, source, *enabled).await {
                Ok(state) => note = Some(state.note()),
                Err(error) => return Err(refused(client, cwd, &error, Conflict::Toggle).await),
            }
        }
        ManagementAction::Save {
            id,
            expected_revision,
            document,
            ..
        } => {
            let Some(id) = id else {
                return Err(Failure::Refused(
                    t("MCP's documents belong to one entry; this save names none.").to_owned(),
                ));
            };
            let patch: Patch = serde_json::from_value(document.clone())
                .map_err(|error| Failure::Refused(format!("mcp.update: {error}")))?;
            let catalog = catalog(client, cwd).await.map_err(Failure::Refused)?;
            let server = resolved(&catalog, id, source)?
                .server()
                .map_err(Failure::Refused)?;
            if server.source == "plugin" {
                return Err(Failure::Refused(PLUGIN.to_owned()));
            }
            let patch = serde_json::to_value(&patch)
                .map_err(|error| Failure::Refused(error.to_string()))?;
            let written = client
                .rpc(
                    "mcp.update",
                    json!({
                        "cwd": cwd,
                        "id": id,
                        "source": server.source,
                        "expectedVersion": expected_revision,
                        "patch": patch,
                    }),
                )
                .await;
            if let Err(error) = written {
                return Err(refused(client, cwd, &error, Conflict::Edit).await);
            }
        }
        ManagementAction::Add { document } => {
            let entry: NewEntry = serde_json::from_value(document.clone())
                .map_err(|error| Failure::Refused(format!("mcp.save: {error}")))?;
            if entry.id.trim().is_empty() {
                return Err(Failure::Refused(
                    t("The add document needs an id.").to_owned(),
                ));
            }
            if !matches!(entry.source.as_str(), "user" | "project") {
                return Err(Failure::Refused(
                    t("The add document needs a source of user or project.").to_owned(),
                ));
            }
            if !entry.configuration.is_object() {
                return Err(Failure::Refused(
                    t("The add document needs a configuration object.").to_owned(),
                ));
            }
            let catalog = catalog(client, cwd).await.map_err(Failure::Refused)?;
            if let Some(existing) = catalog.servers.iter().find(|server| server.id == entry.id) {
                let message = if existing.source == "plugin" {
                    tf(
                        "{id} is already in mcp list; choose another id, or change it through its plugin.",
                        &[("id", &safe_line(&entry.id))],
                    )
                } else {
                    tf(
                        "{id} is already in mcp list; remove it first or choose another id.",
                        &[("id", &safe_line(&entry.id))],
                    )
                };
                return Err(Failure::Refused(message));
            }
            let expected = if entry.source == "project" {
                catalog.project_revision.ok_or_else(|| {
                    Failure::Refused(t("This workspace has no project MCP source.").to_owned())
                })?
            } else {
                catalog.user_revision
            };
            let replaced = catalog
                .invalid
                .iter()
                .any(|invalid| invalid.id == entry.id && invalid.source == entry.source);
            let written = client
                .rpc(
                    "mcp.save",
                    json!({
                        "cwd": cwd,
                        "id": entry.id,
                        "source": entry.source,
                        "expectedVersion": expected,
                        "configuration": entry.configuration,
                    }),
                )
                .await;
            if let Err(error) = written {
                return Err(refused(client, cwd, &error, Conflict::Add).await);
            }
            note = Some(if replaced {
                tf("Replaced {id}.", &[("id", &safe_line(&entry.id))])
            } else {
                tf("Added {id}.", &[("id", &safe_line(&entry.id))])
            });
        }
        ManagementAction::Remove { id, .. } => {
            let catalog = catalog(client, cwd).await.map_err(Failure::Refused)?;
            let source = match resolved(&catalog, id, source)? {
                Resolved::Server(server) => {
                    if server.source == "plugin" {
                        return Err(Failure::Refused(PLUGIN.to_owned()));
                    }
                    server.source
                }
                Resolved::Broken(entry) => entry.source,
            };
            let expected = if source == "project" {
                catalog.project_revision.clone().ok_or_else(|| {
                    Failure::Refused(t("This workspace has no project MCP source.").to_owned())
                })?
            } else {
                catalog.user_revision.clone()
            };
            let written = client
                .rpc(
                    "mcp.remove",
                    json!({
                        "cwd": cwd,
                        "id": id,
                        "source": source,
                        "expectedVersion": expected,
                    }),
                )
                .await;
            if let Err(error) = written {
                return Err(refused(client, cwd, &error, Conflict::Remove).await);
            }
        }
        ManagementAction::Run { id, document, .. } => {
            if document.is_some() {
                return Err(Failure::Refused(
                    t("An MCP server's test takes no input document.").to_owned(),
                ));
            }
            return test(client, cwd, id, source).await;
        }
        ManagementAction::Inspect { id, .. } => return inspect(client, cwd, id, source).await,
    }
    match catalog(client, cwd).await {
        Ok(catalog) => Ok(Answer::Area {
            catalog: Box::new(catalog),
            note,
        }),
        Err(error) if matches!(action, ManagementAction::List | ManagementAction::Reload) => {
            Err(Failure::Refused(error))
        }
        Err(error) => Err(Failure::ReadFailed { note, error }),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Probe {
    status: String,
    #[serde(default)]
    tools: Option<Vec<Tool>>,
    #[serde(default)]
    expired: Option<bool>,
    #[serde(default)]
    missing_scopes: Option<Vec<String>>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Tool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

fn tool_line(tool: &Tool) -> String {
    let name = safe_line(&tool.name);
    match tool.description.as_deref().map(safe_line) {
        Some(description) if !description.is_empty() => format!("{name} — {description}"),
        _ => name,
    }
}

pub fn tools_detail(id: &str, tools: &[Tool]) -> ManagementDetail {
    let lines = if tools.is_empty() {
        vec![t("The server exposes no tools.").to_owned()]
    } else {
        tools.iter().map(tool_line).collect()
    };
    ManagementDetail {
        title: tf("Tools of {id}", &[("id", &safe_line(id))]),
        lines,
    }
}

pub fn tool_row(tool: &Tool) -> String {
    let name = safe_line(&tool.name);
    match tool.description.as_deref().map(safe_line) {
        Some(description) if !description.is_empty() => format!("{name}\t{description}"),
        _ => name,
    }
}

fn probe_failure(probe: &Probe) -> String {
    if let Some(message) = &probe.message {
        return safe_line(message);
    }
    match probe.status.as_str() {
        "authRequired" if probe.expired == Some(true) => {
            t("The server rejected the stored credential; sign in again with mcp login.").to_owned()
        }
        "authRequired" => match &probe.missing_scopes {
            Some(scopes) if !scopes.is_empty() => tf(
                "The server requires additional scopes: {scopes}.",
                &[("scopes", &names(scopes))],
            ),
            _ => t("The server requires authorization; run mcp login ID.").to_owned(),
        },
        status => tf(
            "The probe ended: {status}.",
            &[("status", &safe_line(status))],
        ),
    }
}

fn resolved(catalog: &Catalog, id: &str, source: Option<&str>) -> Result<Resolved, Failure> {
    resolve(catalog, id, source)
        .map_err(|sources| Failure::Refused(more_than_one(id, &sources)))?
        .ok_or_else(|| Failure::Refused(unlisted(id, source)))
}

async fn test(
    client: &mut Client,
    cwd: &str,
    id: &str,
    source: Option<&str>,
) -> Result<Answer, Failure> {
    let server = target(client, cwd, id, source)
        .await
        .map_err(Failure::Refused)?;
    let probe: Probe = client
        .typed(
            "mcp.test",
            json!({"cwd": cwd, "id": server.id, "source": server.source}),
        )
        .await
        .map_err(|error| Failure::Refused(error.to_string()))?;
    if probe.status != "connected" {
        return Err(Failure::Refused(probe_failure(&probe)));
    }
    Ok(Answer::Tools {
        id: server.id,
        tools: probe.tools.unwrap_or_default(),
    })
}

#[derive(Debug, Deserialize)]
struct Inspection {
    enabled: bool,
    configuration: Value,
    #[serde(default)]
    connections: Vec<Connection>,
}

#[derive(Debug, Deserialize)]
struct Connection {
    state: ConnectionState,
    failure: Option<String>,
    #[serde(default)]
    tools: Option<Vec<Tool>>,
}

#[derive(Debug, Deserialize)]
struct ConnectionState {
    status: String,
    #[serde(default)]
    expired: Option<bool>,
}

async fn inspect(
    client: &mut Client,
    cwd: &str,
    id: &str,
    source: Option<&str>,
) -> Result<Answer, Failure> {
    let server = target(client, cwd, id, source)
        .await
        .map_err(Failure::Refused)?;
    let inspection: Inspection = client
        .typed(
            "mcp.inspect",
            json!({"cwd": cwd, "id": server.id, "source": server.source}),
        )
        .await
        .map_err(|error| Failure::Refused(error.to_string()))?;
    let configuration =
        Configuration::decode(&inspection.configuration).map_err(Failure::Refused)?;
    let mut lines = vec![header(
        &server.source,
        configuration.transport(),
        server.auth.as_ref(),
        Some(inspection.enabled),
    )];
    lines.extend(configuration.lines());
    if server.source == "plugin" {
        lines.push(t("Owned by a plugin; change it through Plugins.").to_owned());
    }
    if inspection.connections.is_empty() {
        lines.push(t("No live session connections.").to_owned());
    }
    for (index, connection) in inspection.connections.iter().enumerate() {
        let mut head = tf(
            "Connection {number} · {status}",
            &[
                ("number", &(index + 1).to_string()),
                ("status", &safe_line(&connection.state.status)),
            ],
        );
        if connection.state.expired == Some(true) {
            head.push_str(" expired");
        }
        lines.push(head);
        if let Some(failure) = &connection.failure {
            lines.push(format!("  {}", safe_line(failure)));
        }
        match &connection.tools {
            Some(tools) if !tools.is_empty() => {
                lines.extend(tools.iter().map(|tool| format!("  {}", tool_line(tool))));
            }
            Some(_) => lines.push(format!("  {}", t("The server exposes no tools."))),
            None => lines.push(format!("  {}", t("Tools have not been discovered."))),
        }
    }
    Ok(Answer::Detail(ManagementDetail {
        title: tf("MCP entry {id}", &[("id", &safe_line(&server.id))]),
        lines,
    }))
}

pub(super) async fn view(
    client: &mut Client,
    cwd: &str,
    catalog: &Catalog,
    available: &[ActionKind],
) -> ManagementView {
    let configurations = client.supports(&["mcp.configuration"]);
    let mut groups = Groups::default();
    for source in ["user", "project", "plugin"] {
        for server in catalog
            .servers
            .iter()
            .filter(|server| server.source == source)
        {
            let plugin = server.source == "plugin";
            let mut states = Vec::new();
            let mut lines = Vec::new();
            let mut document = None;
            let edition = if configurations {
                Some(editable(client, cwd, server).await)
            } else {
                None
            };
            match edition {
                None => lines.push(header(
                    &server.source,
                    &server.transport,
                    server.auth.as_ref(),
                    None,
                )),
                Some(Ok(edition)) => match Configuration::decode(&edition.configuration) {
                    Ok(configuration) => {
                        lines.push(header(
                            &server.source,
                            configuration.transport(),
                            server.auth.as_ref(),
                            None,
                        ));
                        lines.extend(configuration.lines());
                        if let (Some(revision), false) = (&edition.revision, plugin) {
                            match seed(&edition.configuration) {
                                Ok(document_value) => {
                                    document = Some(EntryDocument {
                                        revision: revision.clone(),
                                        document: document_value,
                                    });
                                }
                                Err(error) => {
                                    states.push(EntryState::Invalid);
                                    lines.push(error);
                                }
                            }
                        }
                    }
                    Err(error) => {
                        states.push(EntryState::Invalid);
                        lines.push(header(
                            &server.source,
                            &server.transport,
                            server.auth.as_ref(),
                            None,
                        ));
                        lines.push(error);
                    }
                },
                Some(Err(error)) => {
                    states.push(EntryState::Invalid);
                    lines.push(header(
                        &server.source,
                        &server.transport,
                        server.auth.as_ref(),
                        None,
                    ));
                    lines.push(error);
                }
            }
            if plugin {
                states.push(EntryState::ReadOnly);
                lines.push(t("Owned by a plugin; change it through Plugins.").to_owned());
            }
            groups.push(
                source,
                ManagementEntry {
                    id: server.id.clone(),
                    source: Some(server.source.clone()),
                    label: server.id.clone(),
                    detail: lines,
                    enabled: Some(server.enabled),
                    states,
                    actions: offers(server, document.is_some(), available),
                    remove_verb: RemoveVerb::Remove,
                    document,
                    run: None,
                },
            );
        }
        for entry in catalog
            .invalid
            .iter()
            .filter(|entry| entry.source == source)
        {
            let mut actions = vec![ActionKind::Remove];
            actions.retain(|kind| available.contains(kind));
            groups.push(
                source,
                ManagementEntry {
                    id: entry.id.clone(),
                    source: Some(entry.source.clone()),
                    label: entry.id.clone(),
                    detail: vec![
                        header(&entry.source, t("invalid"), None, None),
                        safe_line(&entry.error),
                    ],
                    enabled: None,
                    states: vec![EntryState::Invalid],
                    actions,
                    remove_verb: RemoveVerb::Remove,
                    document: None,
                    run: None,
                },
            );
        }
    }
    ManagementView {
        title: None,
        revision: None,
        document: None,
        create: Some(create()),
        actions: super::area_kinds(available),
        groups: groups.into_vec(),
        issues: issues(catalog),
    }
}

fn offers(server: &Server, has_document: bool, available: &[ActionKind]) -> Vec<ActionKind> {
    let plugin = server.source == "plugin";
    let mut kinds = Vec::new();
    if !plugin {
        kinds.push(ActionKind::Toggle);
    }
    if has_document {
        kinds.push(ActionKind::Edit);
    }
    if !plugin {
        kinds.push(ActionKind::Remove);
    }
    if server.source == "user" || server.enabled {
        kinds.push(ActionKind::Run);
    }
    kinds.push(ActionKind::Inspect);
    kinds.retain(|kind| available.contains(kind));
    kinds
}

fn header(source: &str, transport: &str, auth: Option<&Auth>, enabled: Option<bool>) -> String {
    let mut line = format!("{} · {}", safe_line(source), safe_line(transport));
    if let Some(enabled) = enabled {
        line.push_str(&format!(
            " · {}",
            t(if enabled { "enabled" } else { "disabled" })
        ));
    }
    if let Some(auth) = auth {
        let status = match auth.status.as_str() {
            "required" => t("sign-in required"),
            "authorized" => t("signed in"),
            "expired" => t("sign-in expired"),
            other => other,
        };
        line.push_str(&format!(" · {}", safe_line(status)));
        if let Some(scopes) = &auth.missing_scopes
            && !scopes.is_empty()
        {
            line.push_str(&format!(
                " ({})",
                tf("missing scopes: {scopes}", &[("scopes", &names(scopes))])
            ));
        }
    }
    line
}

fn issues(catalog: &Catalog) -> Vec<String> {
    let mut issues = Vec::new();
    for (source, application) in [
        ("user", Some(&catalog.user_application)),
        ("plugin", catalog.plugin_application.as_ref()),
        ("project", catalog.project_application.as_ref()),
    ] {
        let Some(application) = application else {
            continue;
        };
        for error in [
            application.error.as_ref(),
            application.cleanup_error.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            issues.push(format!(
                "{source} {}",
                tf(
                    "MCP configuration: {error}",
                    &[("error", &safe_line(error))]
                )
            ));
        }
    }
    issues
}

fn create() -> Value {
    json!({
        "id": "example",
        "source": "user",
        "configuration": {
            "type": "stdio",
            "command": "npx",
            "args": ["-y", "@modelcontextprotocol/server-everything"],
            "env": {},
            "enabled": false,
        },
    })
}

fn names(values: &[String]) -> String {
    if values.is_empty() {
        "—".to_owned()
    } else {
        values
            .iter()
            .map(|value| safe_line(value))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn variables_are_names_only_in_the_detail_lines() {
        let configuration = Configuration::decode(&json!({
            "type": "http",
            "endpoint": "https://example.test",
            "headerNames": ["X-Key"],
            "authConfigured": false,
            "oauthConfigured": false,
            "oauth": null,
            "referencedVariables": ["MCP_HOST", "MCP_TOKEN"],
            "unsetVariables": ["MCP_TOKEN"]
        }))
        .unwrap();
        let lines = configuration.lines();
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Variables") && line.contains("MCP_HOST, MCP_TOKEN"))
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Unset variables") && line.contains("MCP_TOKEN"))
        );
    }
}
