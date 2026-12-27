use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use dim_agent_capabilities::host::cancelled_on;
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use rutis_link_e2b::{
    DEFAULT_RENEW_TIMEOUT, DEFAULT_SANDBOX_TIMEOUT, DEFAULT_TEMPLATE, E2bEndpoints,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use crate::settings::{
    ReadSettings, Settings, SettingsChanged, SettingsScope, SourceDeclaration, SourceId,
    settings_changes,
};

pub const SOURCE: &str = "sandbox";
const USER_FILE: &str = "sandbox.json";
const DEFAULT_API_KEY_ENV: &str = "E2B_API_KEY";
const DEFAULT_REMOTE_BINARY_PATH: &str = "/tmp/dim-endpoint";
const DEFAULT_REMOTE_ROOT: &str = "/home/user";
const DEFAULT_RENEW_INTERVAL_SECONDS: u64 = 180;
const DEFAULT_ENDPOINT_RELEASE_REPO: &str = "https://github.com/arcships/dim/releases/download";
const ENDPOINT_BINARY_AUTO: &str = "auto";
const ENDPOINT_BINARY_PREINSTALLED: &str = "preinstalled";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SandboxSettingsError {
    #[error("e2b sandbox settings are not configured; configure the `sandbox` settings source")]
    NotConfigured,
    #[error("e2b apiUrl is not configured in `sandbox` settings")]
    MissingApiUrl,
    #[error("invalid e2b {field}: {message}")]
    InvalidField {
        field: &'static str,
        message: String,
    },
    #[error("e2b API key is missing: set e2b.apiKey in `sandbox` settings or {env_var}")]
    MissingApiKey { env_var: String },
}

fn default_api_key_env() -> String {
    DEFAULT_API_KEY_ENV.to_owned()
}

fn default_template() -> String {
    DEFAULT_TEMPLATE.to_owned()
}

fn default_timeout_seconds() -> u64 {
    DEFAULT_SANDBOX_TIMEOUT.as_secs()
}

fn default_renew_interval_seconds() -> u64 {
    DEFAULT_RENEW_INTERVAL_SECONDS
}

fn default_renew_timeout_seconds() -> u64 {
    DEFAULT_RENEW_TIMEOUT.as_secs()
}

fn default_remote_binary_path() -> String {
    DEFAULT_REMOTE_BINARY_PATH.to_owned()
}

fn default_remote_root() -> String {
    DEFAULT_REMOTE_ROOT.to_owned()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum EndpointPlatform {
    #[default]
    #[serde(rename = "linux-x64")]
    LinuxX64,
    #[serde(rename = "linux-arm64")]
    LinuxArm64,
}

impl EndpointPlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LinuxX64 => "linux-x64",
            Self::LinuxArm64 => "linux-arm64",
        }
    }
}

pub const ENDPOINT_CONTRACT: &str = "fileStorage-hostPlatform-v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointBinarySource {
    Auto {
        platform: EndpointPlatform,
        release_base_url: Url,
        default_release: bool,
    },
    Preinstalled,
    LocalFile(PathBuf),
}

pub fn parse_endpoint_binary_source(
    raw: Option<&str>,
    platform: EndpointPlatform,
    release_base_url: Url,
    default_release: bool,
) -> EndpointBinarySource {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None | Some(ENDPOINT_BINARY_AUTO) => EndpointBinarySource::Auto {
            platform,
            release_base_url,
            default_release,
        },
        Some(ENDPOINT_BINARY_PREINSTALLED) => EndpointBinarySource::Preinstalled,
        Some(path) => EndpointBinarySource::LocalFile(PathBuf::from(path)),
    }
}

pub(crate) fn is_allowed_release_url(url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host() else {
        return false;
    };
    match url.scheme() {
        "https" => true,
        "http" => is_loopback_host(&host),
        _ => false,
    }
}

fn is_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    }
}

pub fn default_endpoint_release_version(pkg_version: &str) -> std::borrow::Cow<'static, str> {
    if let Some(rest) = pkg_version.strip_prefix("0.1.0-alpha.")
        && let Ok(number) = rest.parse::<u64>()
        && number <= 42
    {
        return std::borrow::Cow::Borrowed("0.1.0-alpha.43");
    }
    if pkg_version == "0.6.0-beta.0" {
        return std::borrow::Cow::Borrowed("0.6.0-beta.1");
    }
    std::borrow::Cow::Owned(pkg_version.to_owned())
}

pub(crate) fn is_incompatible_endpoint_release_tag(url: &Url) -> bool {
    let Some(last) = url.path_segments().and_then(|mut parts| parts.next_back()) else {
        return false;
    };
    if last == "v0.6.0-beta.0" {
        return true;
    }
    if let Some(rest) = last.strip_prefix("v0.1.0-alpha.")
        && let Ok(number) = rest.parse::<u64>()
        && (1..=42).contains(&number)
    {
        return true;
    }
    false
}

fn default_endpoint_release_url() -> Url {
    let raw = format!(
        "{DEFAULT_ENDPOINT_RELEASE_REPO}/v{}",
        default_endpoint_release_version(env!("CARGO_PKG_VERSION"))
    );
    Url::parse(&raw).expect("valid default endpoint release URL")
}

fn resolve_release_url(raw: Option<&str>) -> Result<(Url, bool), SandboxSettingsError> {
    let Some(trimmed) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok((default_endpoint_release_url(), true));
    };
    let normalized = trimmed.trim_end_matches('/');
    let url = Url::parse(normalized).map_err(|error| SandboxSettingsError::InvalidField {
        field: "endpointReleaseUrl",
        message: error.to_string(),
    })?;
    if !is_allowed_release_url(&url) {
        return Err(SandboxSettingsError::InvalidField {
            field: "endpointReleaseUrl",
            message: "must use https:// (or http:// on loopback) without embedded credentials"
                .into(),
        });
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(SandboxSettingsError::InvalidField {
            field: "endpointReleaseUrl",
            message: "must not include query parameters or a fragment".into(),
        });
    }
    Ok((url, false))
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct E2bSettingsDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default = "default_api_key_env")]
    pub api_key_env: String,
    #[serde(default = "default_template")]
    pub template: String,
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u64,
    #[serde(default = "default_renew_interval_seconds")]
    pub renew_interval_seconds: u64,
    #[serde(default = "default_renew_timeout_seconds")]
    pub renew_timeout_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_binary: Option<String>,
    #[serde(default)]
    pub endpoint_platform: EndpointPlatform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_release_url: Option<String>,
    #[serde(default = "default_remote_binary_path")]
    pub remote_binary_path: String,
    #[serde(default = "default_remote_root")]
    pub remote_root: String,
}

impl std::fmt::Debug for E2bSettingsDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("E2bSettingsDocument")
            .field("api_url", &self.api_url)
            .field("sandbox_url", &self.sandbox_url)
            .field("domain", &self.domain)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("api_key_env", &self.api_key_env)
            .field("template", &self.template)
            .field("timeout_seconds", &self.timeout_seconds)
            .field("renew_interval_seconds", &self.renew_interval_seconds)
            .field("renew_timeout_seconds", &self.renew_timeout_seconds)
            .field("endpoint_binary", &self.endpoint_binary)
            .field("endpoint_platform", &self.endpoint_platform)
            .field("endpoint_release_url", &self.endpoint_release_url)
            .field("remote_binary_path", &self.remote_binary_path)
            .field("remote_root", &self.remote_root)
            .finish()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2b: Option<E2bSettingsDocument>,
}

#[derive(Clone)]
pub struct ResolvedE2bSettings {
    pub endpoints: E2bEndpoints,
    pub api_key: String,
    pub template: String,
    pub timeout: Duration,
    pub renew_interval: Option<Duration>,
    pub renew_timeout: Duration,
    pub endpoint_binary: EndpointBinarySource,
    pub endpoint_platform: EndpointPlatform,
    pub endpoint_release_url: Url,
    pub endpoint_default_release: bool,
    pub remote_binary_path: String,
    pub remote_root: String,
}

impl std::fmt::Debug for ResolvedE2bSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedE2bSettings")
            .field("endpoints", &self.endpoints)
            .field("api_key", &"<redacted>")
            .field("template", &self.template)
            .field("timeout", &self.timeout)
            .field("renew_interval", &self.renew_interval)
            .field("renew_timeout", &self.renew_timeout)
            .field("endpoint_binary", &self.endpoint_binary)
            .field("endpoint_platform", &self.endpoint_platform)
            .field("endpoint_release_url", &self.endpoint_release_url)
            .field("remote_binary_path", &self.remote_binary_path)
            .field("remote_root", &self.remote_root)
            .finish()
    }
}

pub fn source_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: USER_FILE.into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "e2b": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "apiUrl": { "type": "string", "minLength": 1 },
                        "sandboxUrl": { "type": "string", "minLength": 1 },
                        "domain": { "type": "string", "minLength": 1 },
                        "apiKey": { "type": "string", "minLength": 1, "writeOnly": true },
                        "apiKeyEnv": {
                            "type": "string",
                            "pattern": "^[A-Za-z_][A-Za-z0-9_]*$",
                            "default": DEFAULT_API_KEY_ENV
                        },
                        "template": {
                            "type": "string",
                            "minLength": 1,
                            "default": DEFAULT_TEMPLATE
                        },
                        "timeoutSeconds": {
                            "type": "integer",
                            "minimum": 10,
                            "maximum": 86400,
                            "default": DEFAULT_SANDBOX_TIMEOUT.as_secs()
                        },
                        "renewIntervalSeconds": {
                            "type": "integer",
                            "minimum": 0,
                            "maximum": 43200,
                            "default": DEFAULT_RENEW_INTERVAL_SECONDS
                        },
                        "renewTimeoutSeconds": {
                            "type": "integer",
                            "minimum": 30,
                            "maximum": 86400,
                            "default": DEFAULT_RENEW_TIMEOUT.as_secs()
                        },
                        "endpointBinary": { "type": "string", "minLength": 1 },
                        "endpointPlatform": {
                            "type": "string",
                            "enum": ["linux-x64", "linux-arm64"],
                            "default": "linux-x64"
                        },
                        "endpointReleaseUrl": { "type": "string", "minLength": 1 },
                        "remoteBinaryPath": {
                            "type": "string",
                            "minLength": 1,
                            "default": DEFAULT_REMOTE_BINARY_PATH
                        },
                        "remoteRoot": {
                            "type": "string",
                            "minLength": 1,
                            "default": DEFAULT_REMOTE_ROOT
                        }
                    }
                }
            }
        }),
        user_only: vec!["/e2b".into()],
    }
}

pub struct SandboxSettings {
    document: RwLock<SandboxDocument>,
}

impl SandboxSettings {
    pub fn new(document: SandboxDocument) -> Self {
        Self {
            document: RwLock::new(document),
        }
    }

    pub fn update(&self, document: SandboxDocument) {
        *self.document.write().unwrap() = document;
    }

    pub fn snapshot(&self) -> SandboxDocument {
        self.document.read().unwrap().clone()
    }

    pub fn resolve_e2b(&self) -> Result<ResolvedE2bSettings, SandboxSettingsError> {
        let doc = self.snapshot();
        let e2b = doc.e2b.ok_or(SandboxSettingsError::NotConfigured)?;
        resolve_e2b_document(&e2b)
    }
}

fn resolve_e2b_document(
    doc: &E2bSettingsDocument,
) -> Result<ResolvedE2bSettings, SandboxSettingsError> {
    let api_url_raw = doc
        .api_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(SandboxSettingsError::MissingApiUrl)?;
    let api_url = Url::parse(api_url_raw).map_err(|error| SandboxSettingsError::InvalidField {
        field: "apiUrl",
        message: error.to_string(),
    })?;
    let mut endpoints =
        E2bEndpoints::new(api_url).map_err(|error| SandboxSettingsError::InvalidField {
            field: "apiUrl",
            message: error.to_string(),
        })?;
    if let Some(raw_sandbox_url) = doc
        .sandbox_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let sandbox_url =
            Url::parse(raw_sandbox_url).map_err(|error| SandboxSettingsError::InvalidField {
                field: "sandboxUrl",
                message: error.to_string(),
            })?;
        endpoints = endpoints.with_sandbox_url(sandbox_url).map_err(|error| {
            SandboxSettingsError::InvalidField {
                field: "sandboxUrl",
                message: error.to_string(),
            }
        })?;
    }
    if let Some(domain) = doc
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        endpoints = endpoints.with_domain(domain);
    }

    let env_var = if doc.api_key_env.trim().is_empty() {
        DEFAULT_API_KEY_ENV.to_owned()
    } else {
        doc.api_key_env.trim().to_owned()
    };
    let api_key = doc
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var(&env_var)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
        .ok_or(SandboxSettingsError::MissingApiKey { env_var })?;

    let timeout = Duration::from_secs(doc.timeout_seconds);
    let renew_interval =
        (doc.renew_interval_seconds > 0).then(|| Duration::from_secs(doc.renew_interval_seconds));
    let renew_timeout = Duration::from_secs(doc.renew_timeout_seconds);
    if let Some(interval) = renew_interval {
        if interval >= timeout {
            return Err(SandboxSettingsError::InvalidField {
                field: "renewIntervalSeconds",
                message: "must be less than timeoutSeconds (or 0 to disable renewal)".into(),
            });
        }
        if renew_timeout <= interval {
            return Err(SandboxSettingsError::InvalidField {
                field: "renewTimeoutSeconds",
                message: "must be greater than renewIntervalSeconds".into(),
            });
        }
    }

    let (endpoint_release_url, endpoint_default_release) =
        resolve_release_url(doc.endpoint_release_url.as_deref())?;
    let endpoint_binary = parse_endpoint_binary_source(
        doc.endpoint_binary.as_deref(),
        doc.endpoint_platform,
        endpoint_release_url.clone(),
        endpoint_default_release,
    );

    Ok(ResolvedE2bSettings {
        endpoints,
        api_key,
        template: doc.template.clone(),
        timeout,
        renew_interval,
        renew_timeout,
        endpoint_binary,
        endpoint_platform: doc.endpoint_platform,
        endpoint_release_url,
        endpoint_default_release,
        remote_binary_path: doc.remote_binary_path.clone(),
        remote_root: doc.remote_root.clone(),
    })
}

pub struct SandboxSettingsPlugin {
    settings: Key<Settings>,
    order: Arc<Mutex<()>>,
}

impl SandboxSettingsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            order: Arc::new(Mutex::new(())),
        })
    }
}

impl DynPlugin for SandboxSettingsPlugin {
    fn name(&self) -> &str {
        "SandboxSettings"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let source = settings.register(ctx, source_declaration())?;
            let owner = Arc::new(SandboxSettings::new(SandboxDocument::default()));
            if let Err(error) = reload(&settings, &source, &owner, &self.order).await {
                return Err(rutis::Error::from(ErrorKind::PluginFailed(error)));
            }
            ctx.provide_as::<SandboxSettings>(owner.clone())?;

            let settings = settings.clone();
            let order = self.order.clone();
            ctx.listen::<SettingsChanged>()
                .name(settings_changes(SOURCE))
                .on(move |_, _| {
                    let settings = settings.clone();
                    let source = source.clone();
                    let owner = owner.clone();
                    let order = order.clone();
                    async move {
                        if let Err(error) = reload(&settings, &source, &owner, &order).await {
                            tracing::warn!(%error, "sandbox settings were not updated");
                        }
                        Ok(None)
                    }
                })?;
            Ok(Effect::Done)
        })
    }
}

async fn reload(
    settings: &Settings,
    source: &SourceId,
    owner: &SandboxSettings,
    order: &Mutex<()>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let _guard = order.lock().await;
    let cancel = CancellationToken::new();
    let value = settings
        .read(
            ReadSettings {
                source: source.clone(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await?;
    let document: SandboxDocument = serde_json::from_value(value)?;
    owner.update(document);
    Ok(())
}
