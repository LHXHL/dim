use crate::{Result, client::Client, sanitize::safe_line};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub user_revision: String,
    pub project_revision: Option<String>,
    pub servers: Vec<Server>,
    #[serde(default)]
    pub invalid: Vec<Invalid>,
    pub user_application: Application,
    #[serde(default)]
    pub plugin_application: Option<Application>,
    pub project_application: Option<Application>,
}
#[derive(Clone, Deserialize)]
pub struct Invalid {
    pub id: String,
    pub source: String,
    pub error: String,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub id: String,
    pub source: String,
    pub enabled: bool,
    pub transport: String,
    pub auth: Option<Auth>,
    #[serde(default)]
    pub referenced_variables: Vec<String>,
    #[serde(default)]
    pub unset_variables: Vec<String>,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Auth {
    pub status: String,
    pub missing_scopes: Option<Vec<String>>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Application {
    pub error: Option<String>,
    pub cleanup_error: Option<String>,
}

pub async fn catalog_report(client: &mut Client, cwd: &str) -> Result<(Vec<String>, Vec<String>)> {
    let catalog: Catalog = client.typed("mcp.catalog", json!({"cwd": cwd})).await?;
    let mut rows = Vec::new();
    for server in catalog.servers {
        rows.push(format!(
            "{:?}\t{}\t{}\t{}\t{}",
            server.id,
            safe_line(&server.source),
            safe_line(&server.transport),
            if server.enabled {
                "enabled"
            } else {
                "disabled"
            },
            safe_line(
                match server.auth.as_ref().map(|auth| auth.status.as_str()) {
                    Some("required") => "sign-in required",
                    Some("authorized") => "signed in",
                    Some("expired") => "sign-in expired",
                    Some(other) => other,
                    None => "—",
                }
            )
        ));
        if let Some(scopes) = server.auth.and_then(|auth| auth.missing_scopes) {
            rows.push(format!(
                "  Missing scopes: {}",
                safe_line(&scopes.join(", "))
            ));
        }
        if !server.referenced_variables.is_empty() {
            rows.push(format!(
                "  Variables: {}",
                safe_line(&server.referenced_variables.join(", "))
            ));
        }
        if !server.unset_variables.is_empty() {
            rows.push(format!(
                "  Unset variables: {}",
                safe_line(&server.unset_variables.join(", "))
            ));
        }
    }
    for entry in catalog.invalid {
        rows.push(format!(
            "{:?}\t{}\tinvalid\t{}",
            entry.id,
            safe_line(&entry.source),
            safe_line(&entry.error)
        ));
    }
    let mut notes = if rows.is_empty() {
        vec!["No MCP server is configured.".to_owned()]
    } else {
        vec![
            "Columns: ID, source, transport, enablement, authorization.\nAn enabled entry runs its command or endpoint. Project entries start disabled until you run mcp enable ID.\nSign in with mcp login ID; sign out with mcp logout ID.\nA row with `invalid` where its transport belongs did not decode; fix or remove it.\nVariables and unset variables are names only, never values.".to_owned(),
        ]
    };
    for (source, application) in [
        ("user", Some(catalog.user_application)),
        ("plugin", catalog.plugin_application),
        ("project", catalog.project_application),
    ] {
        if let Some(application) = application {
            for error in [application.error, application.cleanup_error]
                .into_iter()
                .flatten()
            {
                notes.push(format!("{source} MCP configuration: {}", safe_line(&error)));
            }
        }
    }
    Ok((rows, notes))
}

pub const SOURCES: [&str; 3] = ["user", "project", "plugin"];

pub fn source(value: &str) -> Option<&str> {
    SOURCES.into_iter().find(|source| *source == value)
}

pub fn take_source<'a>(
    words: &[&'a str],
) -> std::result::Result<(Option<&'a str>, Vec<&'a str>), String> {
    let mut named = None;
    let mut rest = Vec::new();
    let mut words = words.iter().copied();
    while let Some(word) = words.next() {
        if word == "--source" {
            let value = words
                .next()
                .ok_or("--source requires a value: user, project or plugin")?;
            if named.replace(value).is_some() {
                return Err("Supply --source only once".into());
            }
        } else {
            rest.push(word);
        }
    }
    match named {
        Some(value) => match source(value) {
            Some(source) => Ok((Some(source), rest)),
            None => Err(format!("--source is user, project or plugin, not {value}")),
        },
        None => Ok((None, rest)),
    }
}

pub enum Resolved {
    Server(Server),
    Broken(Invalid),
}

impl Resolved {
    pub fn source(&self) -> &str {
        match self {
            Self::Server(server) => &server.source,
            Self::Broken(entry) => &entry.source,
        }
    }

    pub fn server(self) -> std::result::Result<Server, String> {
        match self {
            Self::Server(server) => Ok(server),
            Self::Broken(entry) => Err(entry.error),
        }
    }
}

pub fn resolve(
    catalog: &Catalog,
    id: &str,
    source: Option<&str>,
) -> std::result::Result<Option<Resolved>, Vec<String>> {
    let named = |listed: &str| source.is_none_or(|source| listed == source);
    let listed: Vec<Resolved> = catalog
        .servers
        .iter()
        .filter(|server| server.id == id && named(&server.source))
        .cloned()
        .map(Resolved::Server)
        .chain(
            catalog
                .invalid
                .iter()
                .filter(|entry| entry.id == id && named(&entry.source))
                .cloned()
                .map(Resolved::Broken),
        )
        .collect();
    let mut sources: Vec<String> = Vec::new();
    for entry in &listed {
        let source = entry.source();
        if !sources.iter().any(|seen| seen.as_str() == source) {
            sources.push(source.to_owned());
        }
    }
    match sources.len() {
        0 => Ok(None),
        1 => Ok(listed.into_iter().next()),
        _ => Err(sources),
    }
}

pub fn error(error: crate::Error) -> crate::Error {
    let code = error
        .downcast_ref::<crate::client::RpcError>()
        .and_then(|error| error.data.as_ref())
        .and_then(|data| data.get("appError"))
        .and_then(Value::as_str);
    let action = match code {
        Some("mcp_auth_unsupported") => {
            "OAuth is unavailable for this entry; check its transport, static credentials and store format"
        }
        Some("mcp_auth_discovery_failed") => {
            "Check the server metadata or set oauth.authServerMetadataUrl"
        }
        Some("mcp_auth_client_required") => {
            "Set oauth.clientId; after an issuer change, sign out first"
        }
        Some("mcp_auth_attempt_closed") => {
            "Sign-in expired or was replaced; run mcp login ID again"
        }
        Some("mcp_auth_callback_invalid") => "Paste the full callback URL for this sign-in attempt",
        Some("mcp_auth_failed") => {
            "Authorization was refused; fix the cause and run mcp login ID again"
        }
        Some("mcp_auth_unavailable") => {
            "Authorization service or credential storage is unavailable; retry"
        }
        Some("mcp_unavailable") => {
            "Enable the MCP entry and retry; inspect mcp list for configuration errors"
        }
        _ => return error,
    };
    action.into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Started {
    pub attempt_id: String,
    pub authorization_url: String,
    pub redirect_uri: String,
    pub resource: String,
    pub issuer: String,
    pub expires_at: u64,
}

pub async fn session_report(client: &mut Client, session: &str) -> Result<Vec<String>> {
    let state: State = client
        .typed("session.mcp", json!({"sessionId":session}))
        .await?;
    let mut lines = Vec::new();
    for server in state.servers {
        lines.push(format!("{:?}\t{}", server.id, safe_line(&server.state)));
        if server.state == "auth_required" {
            lines.push(format!(
                "  Sign in with mcp login {:?} or /mcp login {:?}.",
                server.id, server.id
            ));
        } else if let Some(message) = &server.message {
            lines.push(format!("  {}", safe_line(message)));
        }
        if let Some(rejection) = &server.rejection {
            lines.push(format!(
                "  Version {} rejected: {}",
                safe_line(&rejection.version),
                safe_line(&rejection.reason)
            ));
        }
    }
    if let Some(error) = &state.catalog_error {
        lines.push(format!("MCP catalog: {}", safe_line(error)));
    }
    Ok(lines)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub session_id: String,
    pub servers: Vec<Status>,
    #[serde(default)]
    pub catalog_error: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub id: String,
    pub state: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub rejection: Option<Rejection>,
}
#[derive(Deserialize)]
pub struct Rejection {
    pub version: String,
    pub reason: String,
}

pub use dim_client::callback::Capture;
