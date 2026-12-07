use super::*;
use crate::session_tree::lines;
use dim_agent_runtime::Session;
use dim_agent_types::{ModelConfiguration, StartupAuth, StartupConnectionSource};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartupInput {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub connection: Option<StartupConnectionInput>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub context_window: Option<u64>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub auto_compact_window: Option<AutoCompactWindow>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartupConnectionInput {
    pub api_format: ModelProtocol,
    pub base_url: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub api_key: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub auth_token: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

impl std::fmt::Debug for StartupConnectionInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StartupConnectionInput([redacted])")
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum AutoCompactWindow {
    Auto(AutoWindow),
    Percent(CompactPercent),
    Tokens(u64),
}

/// The shaping floor's effect on a startup's auto-compaction window, on the
/// replies of the operations that adopted it (#2235): the startup parameter
/// as it was requested — `auto`, a percentage or the resolved token count —
/// and the tokens in force after the floor.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoCompactWindowElevation {
    pub requested: AutoCompactWindow,
    pub effective_tokens: u64,
}

impl Serialize for AutoCompactWindow {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto(auto) => auto.serialize(serializer),
            Self::Percent(percent) => percent.serialize(serializer),
            Self::Tokens(tokens) => tokens.serialize(serializer),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoWindow {
    Auto,
}

/// A compaction window given as a percentage of the model's adopted context
/// capacity, such as `"40%"` (#2235). Zero and values above 100 are invalid.
#[derive(Clone, Copy, Debug)]
pub struct CompactPercent(f64);

impl Serialize for CompactPercent {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let percent = self.0;
        let text = if percent == percent.trunc() {
            format!("{}%", percent as u64)
        } else {
            format!("{}%", percent)
        };
        serializer.serialize_str(&text)
    }
}

impl<'de> Deserialize<'de> for CompactPercent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        let percent = text
            .strip_suffix('%')
            .and_then(|number| number.parse::<f64>().ok())
            .filter(|percent| *percent > 0.0 && *percent <= 100.0);
        percent.map(Self).ok_or_else(|| {
            serde::de::Error::custom(
                "Auto-compaction percentage must be a positive number ending in %, at most 100",
            )
        })
    }
}

use dim_agent_types::compaction_settings::{compact_window_floor, compact_window_percent_tokens};

/// The tokens a compaction window of `percent` of the capacity is.
fn compact_window_tokens(percent: CompactPercent, context_window: u64) -> u64 {
    compact_window_percent_tokens(percent.0, context_window)
}

pub(super) struct Binding {
    pub(super) source: StartupConnectionSource,
    pub(super) connection: HttpModelConnection,
    pub(super) scope: Option<String>,
}

pub(super) fn same_destination(a: &StartupConnectionSource, b: &StartupConnectionSource) -> bool {
    a.api_format == b.api_format
        && a.base_url == b.base_url
        && a.auth == b.auth
        && a.header_names == b.header_names
}

#[derive(Default)]
pub(super) struct StartupBindings {
    pub(super) connections: HashMap<String, Binding>,
    pub(super) routes: super::scoped_routes::Routes,
    owners: HashMap<String, HashSet<String>>,
    watched: HashMap<String, uuid::Uuid>,
}

/// Holds an unclaimed binding until Session creation or adoption succeeds.
pub struct StartupSelection {
    pub model: ModelSelection,
    pub(super) owner: Arc<ProviderService>,
    pub(super) pending: Option<String>,
    /// The shaping floor's raise of the startup's auto-compaction window,
    /// when it applied; absent when the window was at or above the floor or
    /// the startup carried none (#2235).
    pub auto_compact_window_elevation: Option<AutoCompactWindowElevation>,
}

impl Drop for StartupSelection {
    fn drop(&mut self) {
        if let Some(id) = &self.pending {
            let mut bindings = self.owner.startup.lock().unwrap();
            if !bindings.owners.contains_key(id) {
                bindings.connections.remove(id);
            }
        }
    }
}

pub(super) fn normalize_base_url(base_url: &str) -> Result<String, HostError> {
    let url = reqwest::Url::parse(base_url).map_err(|_| failure("Invalid startup base URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || base_url.trim() != base_url
        || base_url.bytes().any(|byte| byte.is_ascii_control())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(failure(
            "Startup base URL must be HTTP(S), without user info, query or fragment",
        ));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

impl StartupConnectionInput {
    pub(super) fn admit(self) -> Result<(StartupConnectionSource, HttpModelConnection), HostError> {
        if self.api_format == ModelProtocol::Bedrock {
            return Err(failure(
                "Direct startup does not support signed Bedrock; use a configured Provider",
            ));
        }
        let base_url = normalize_base_url(&self.base_url)?;
        if self.api_key.is_some() && self.auth_token.is_some() {
            return Err(failure(
                "Supply either DIM_API_KEY or DIM_AUTH_TOKEN, not both",
            ));
        }
        let auth = if self.api_key.is_some() {
            StartupAuth::ApiKey
        } else if self.auth_token.is_some() {
            StartupAuth::Bearer
        } else {
            StartupAuth::Anonymous
        };
        for credential in [&self.api_key, &self.auth_token].into_iter().flatten() {
            if credential.is_empty() || reqwest::header::HeaderValue::from_str(credential).is_err()
            {
                return Err(failure("Invalid startup credential"));
            }
        }
        let mut headers = HashMap::new();
        for (name, value) in self.headers {
            let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| failure("Invalid startup header name"))?
                .as_str()
                .to_owned();
            let value = value.trim_matches([' ', '\t']);
            reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| failure("Invalid startup header value"))?;
            if headers.insert(name, value.to_owned()).is_some() {
                return Err(failure("Duplicate startup header name"));
            }
        }
        let generated_auth = match (auth, self.api_format) {
            (StartupAuth::Anonymous, _) => None,
            (StartupAuth::ApiKey, ModelProtocol::Anthropic) => Some("x-api-key"),
            (StartupAuth::ApiKey, ModelProtocol::Gemini) => Some("x-goog-api-key"),
            _ => Some("authorization"),
        };
        if generated_auth.is_some_and(|name| headers.contains_key(name)) {
            return Err(failure(
                "Custom header conflicts with generated startup authentication",
            ));
        }
        let mut header_names: Vec<_> = headers.keys().cloned().collect();
        header_names.sort();
        let source = StartupConnectionSource {
            id: uuid::Uuid::new_v4().to_string(),
            api_format: self.api_format,
            base_url,
            auth,
            header_names,
        };
        let connection = HttpModelConnection {
            protocol: source.api_format,
            base_url: source.base_url.clone(),
            network: ModelNetwork::default(),
            headers,
            bearer: self.auth_token,
            api_key: self.api_key,
            preset: None,
        };
        Ok((source, connection))
    }
}

impl ProviderService {
    /// Resolves a startup model and validates its Session-only declarations.
    /// No Provider, preference or credential record is written. A startup
    /// without a direct connection binds the connection's configured temporary
    /// route, so the first request uses the route the selection was admitted
    /// on.
    #[expect(
        clippy::too_many_arguments,
        reason = "a startup call carries its target, limits, current configuration and route together"
    )]
    pub async fn startup_configuration(
        self: &Arc<Self>,
        target: crate::protocol::ModelSelection,
        cwd: &Path,
        preferences: ModelPreferences,
        input: StartupInput,
        selection_scope: Option<&str>,
        current: Option<&ModelConfiguration>,
        cancel: &CancellationToken,
    ) -> Result<StartupSelection, HostError> {
        self.check(cancel)?;
        let requested_window = input.auto_compact_window.clone();
        for value in [input.context_window, input.max_output_tokens]
            .into_iter()
            .flatten()
        {
            if !limit_valid(value) {
                return Err(failure("Model limits must be positive safe JSON integers"));
            }
        }
        if target
            .provider
            .as_ref()
            .is_some_and(|id| id.trim().is_empty())
            || target
                .model_id
                .as_ref()
                .is_some_and(|id| id.trim().is_empty())
            || (target.provider.is_some() && target.model_id.is_none())
        {
            return Err(failure(
                "Supply a non-empty model ID, optionally with its Provider",
            ));
        }
        if input.connection.is_some() && target.provider.is_some() {
            return Err(failure(
                "Direct startup cannot be combined with an explicit Provider",
            ));
        }
        let admitted = match input.connection {
            Some(connection) => Some(connection.admit()?),
            None if target.provider.is_none() => current
                .and_then(|model| model.metadata.as_ref())
                .and_then(|metadata| metadata.startup.as_ref())
                .and_then(|startup| startup.connection.as_ref())
                .map(|source| {
                    self.startup_connection(source)
                        .map(|connection| (source.clone(), connection))
                })
                .transpose()?,
            None => None,
        };
        let mut model = if let Some((source, _)) = &admitted {
            let model_id = target
                .model_id
                .clone()
                .or_else(|| current.map(|model| model.model_id.clone()))
                .ok_or_else(|| failure("Direct startup requires --model or DIM_MODEL"))?;
            let previous = current.filter(|model| {
                model.model_id == model_id
                    && provider_protocol(model.metadata.as_ref()) == Some(source.api_format)
                    && model
                        .metadata
                        .as_ref()
                        .and_then(|metadata| metadata.startup.as_ref())
                        .is_some_and(|startup| startup.connection.is_some())
            });
            let mut descriptor = serde_json::json!({"id": model_id});
            if let Some(limit) = input.context_window {
                descriptor["contextWindow"] = limit.into();
            }
            if let Some(limit) = input.max_output_tokens {
                descriptor["maxOutputTokens"] = limit.into();
            }
            let provider_id = match source.api_format {
                ModelProtocol::Anthropic => "anthropic",
                ModelProtocol::OpenaiChat | ModelProtocol::OpenaiResponses => "openai",
                ModelProtocol::OpenaiCompatible => "custom-provider",
                ModelProtocol::Gemini => "google",
                ModelProtocol::Xai | ModelProtocol::XaiResponses => "xai",
                ModelProtocol::Bedrock => "amazon-bedrock",
            };
            let projection = ProviderProjection {
                provider_id: provider_id.into(),
                models: self
                    .bundled
                    .model(provider_id, &model_id)
                    .into_iter()
                    .collect(),
                ..Default::default()
            };
            let mut entry = self
                .bundled
                .project(&projection, &descriptor)
                .map_err(failure)?;
            entry.resolve_service_tier(Some(source.api_format));
            let mut snapshot = match previous {
                Some(model) => model.capability_snapshot.clone().ok_or_else(|| failure("Model capabilities are not adopted"))?,
                None => ModelCapabilitySnapshot {
                target: ModelId { provider_id: source.id.clone(), model_id: model_id.clone() },
                // A temporary connection has no Provider record to edit, so the
                // declare path is the one this admission itself reads.
                capabilities: entry.capabilities.declared()
                    .ok_or_else(|| failure(format!("Model {model_id} declares no {}; supply DIM_MAX_CONTEXT_TOKENS and DIM_MAX_OUTPUT_TOKENS or configure the model descriptor", entry.capabilities.missing_limits().join(" or "))))?,
                reasoning: entry.metadata.as_ref().and_then(|metadata| metadata.reasoning.clone()),
                service_tier: entry
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.service_tier.clone()),
                },
            };
            snapshot.target.provider_id = source.id.clone();
            let base = previous
                .and_then(|model| model.config.clone())
                .unwrap_or_else(|| ModelConfig {
                    max_tokens: Some(output_allowance(
                        snapshot.capabilities.context_window,
                        snapshot.capabilities.max_output_tokens,
                    ) as f64),
                    ..Default::default()
                });
            let base = preferences::catalog_defaults(&base, &snapshot, source.api_format);
            let config = preferences::configure(&preferences, &snapshot, source.api_format, &base)
                .map_err(failure)?;
            ModelSelection {
                provider_id: source.id.clone(),
                model_id,
                capability_snapshot: Some(snapshot),
                config: Some(config),
                metadata: Some(dim_agent_types::RequestMetadata {
                    startup: previous
                        .and_then(|model| model.metadata.as_ref())
                        .and_then(|metadata| metadata.startup.clone()),
                    extensions: serde_json::Map::from_iter([(
                        "providerProtocol".into(),
                        serde_json::json!(source.api_format),
                    )]),
                    ..Default::default()
                }),
            }
        } else if let Some(current) = current.filter(|_| target.model_id.is_none()) {
            let protocol = provider_protocol(current.metadata.as_ref())
                .ok_or_else(|| failure("Missing adopted model protocol"))?;
            let snapshot = current
                .capability_snapshot
                .as_ref()
                .ok_or_else(|| failure("Model capabilities are not adopted"))?;
            let config = preferences::configure(
                &preferences,
                snapshot,
                protocol,
                &current.config.clone().unwrap_or_default(),
            )
            .map_err(failure)?;
            ModelSelection {
                provider_id: current.provider_id.clone(),
                model_id: current.model_id.clone(),
                capability_snapshot: current.capability_snapshot.clone(),
                config: Some(config),
                metadata: current.metadata.clone(),
            }
        } else {
            let explicit = match (target.provider, target.model_id) {
                (Some(provider_id), Some(model_id)) => Some(ModelId {
                    provider_id,
                    model_id,
                }),
                (None, Some(model_id)) => Some(
                    self.startup_target(
                        &model_id,
                        cwd,
                        (input.context_window, input.max_output_tokens),
                        selection_scope,
                        cancel,
                    )
                    .await?,
                ),
                (None, None) => None,
                _ => unreachable!("target validated"),
            };
            self.configuration_with_limits(
                explicit,
                Some(cwd),
                preferences,
                Saved::ALL,
                (input.context_window, input.max_output_tokens),
                selection_scope,
                cancel,
            )
            .await?
            .0
        };
        let snapshot = model
            .capability_snapshot
            .as_mut()
            .expect("Provider adopts capabilities");
        if let Some(limit) = input.context_window {
            if model.provider_id == "openai-codex" {
                let maximum = self
                    .bundled
                    .model(&model.provider_id, &model.model_id)
                    .and_then(|entry| entry.codex_context_window_ceiling());
                super::models::validate_context_window(limit, maximum).map_err(failure)?;
            }
            snapshot.capabilities.context_window = limit;
        }
        if let Some(limit) = input.max_output_tokens {
            snapshot.capabilities.max_output_tokens = limit;
        }
        let allowance = output_allowance(
            snapshot.capabilities.context_window,
            snapshot.capabilities.max_output_tokens,
        );
        model.config.get_or_insert_default().max_tokens = Some(allowance as f64);
        let metadata = model.metadata.get_or_insert_default();
        let startup = metadata.startup.get_or_insert_default();
        let capacity = snapshot.capabilities.context_window;
        // A resume or a model-only startup adoption names no window: the
        // adopted configuration's own choice carries over (#2235 PR 1b), so
        // `--resume <id> --model B` without `--autocompact` keeps the
        // explicit value or explicit auto the session already ran with. A
        // startup without either gains no fields here, and the window input
        // below overwrites whatever carried over.
        if input.auto_compact_window.is_none()
            && let Some(adopted) = current
                .and_then(|model| model.metadata.as_ref())
                .and_then(|metadata| metadata.startup.as_ref())
            && (adopted.auto_compact_window.is_some() || adopted.auto_compact_window_explicit)
        {
            startup.auto_compact_window = adopted.auto_compact_window;
            startup.auto_compact_window_explicit = adopted.auto_compact_window_explicit;
        }
        match input.auto_compact_window {
            Some(AutoCompactWindow::Auto(_)) => {
                // An explicit `auto` holds no window, yet it is a choice: the
                // explicit fact keeps persisted compaction settings off this
                // session (#2235 PR 1b).
                startup.auto_compact_window = None;
                startup.auto_compact_window_explicit = true;
            }
            Some(AutoCompactWindow::Tokens(tokens)) => {
                if tokens == 0 || tokens > snapshot.capabilities.context_window {
                    return Err(failure(
                        "Auto-compaction window must be positive and no larger than the context capacity",
                    ));
                }
                startup.auto_compact_window = Some(tokens);
                startup.auto_compact_window_explicit = false;
            }
            Some(AutoCompactWindow::Percent(percent)) => {
                startup.auto_compact_window = Some(compact_window_tokens(percent, capacity));
                startup.auto_compact_window_explicit = false;
            }
            None => {}
        }
        if startup
            .auto_compact_window
            .is_some_and(|window| window > snapshot.capabilities.context_window)
        {
            return Err(failure(
                "Auto-compaction window exceeds the adopted context capacity",
            ));
        }
        // The shaping floor keeps a narrow window off the resident parts
        // (#2235): a window below min(32k, 10% of the capacity) rises to it,
        // and the reply carries the raise (#2235).
        let mut elevation = None;
        if let Some(window) = startup.auto_compact_window {
            let floor = compact_window_floor(capacity);
            if window < floor {
                startup.auto_compact_window = Some(floor);
                tracing::warn!(
                    capacity,
                    floor,
                    window,
                    "Auto-compaction window raised to the shaping floor"
                );
                elevation = Some(AutoCompactWindowElevation {
                    requested: requested_window.unwrap_or(AutoCompactWindow::Tokens(window)),
                    effective_tokens: floor,
                });
            }
        }
        let direct_connection = admitted.is_some();
        let pending = if let Some((mut source, connection)) = admitted {
            if let Some(previous) = current
                .and_then(|model| model.metadata.as_ref())
                .and_then(|metadata| metadata.startup.as_ref())
                .and_then(|startup| startup.connection.as_ref())
                && same_destination(previous, &source)
                && !self
                    .startup
                    .lock()
                    .unwrap()
                    .connections
                    .contains_key(&previous.id)
            {
                source.id = previous.id.clone();
                model.provider_id = source.id.clone();
                snapshot.target.provider_id = source.id.clone();
            }
            let id = source.id.clone();
            startup.connection = Some(source.clone());
            self.startup.lock().unwrap().connections.insert(
                id.clone(),
                Binding {
                    source,
                    connection,
                    scope: None,
                },
            );
            Some(id)
        } else {
            if let Some(source) = &startup.connection {
                self.startup_connection(source)?;
            }
            None
        };
        if !direct_connection
            && pending.is_none()
            && let Some(scope) = selection_scope
            && self
                .scoped_route_destination(scope, &model.provider_id)
                .is_some()
            && let Some(mut admission) = self.scoped_model(scope, &model).map_err(|_| {
                failure("The configured model route does not match the selected model")
            })?
        {
            admission.auto_compact_window_elevation = elevation;
            return Ok(admission);
        }
        Ok(StartupSelection {
            model,
            owner: self.clone(),
            pending,
            auto_compact_window_elevation: elevation,
        })
    }

    async fn startup_target(
        self: &Arc<Self>,
        model_id: &str,
        cwd: &Path,
        limits: (Option<u64>, Option<u64>),
        selection_scope: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<ModelId, HostError> {
        let effective = self
            .configuration_with_limits(
                None,
                Some(cwd),
                ModelPreferences::default(),
                Saved::Withhold,
                limits,
                selection_scope,
                cancel,
            )
            .await;
        self.check(cancel)?;
        let mut catalog_error = None;
        if let Err(error @ HostError::Cancelled(_)) = effective {
            return Err(error);
        }
        if let Ok((effective, _)) = effective {
            let catalog = self
                .catalog_target(
                    effective.provider_id.clone(),
                    model_id.to_owned(),
                    selection_scope.and_then(|scope| {
                        self.scoped_route_destination(scope, &effective.provider_id)
                    }),
                    cancel,
                )
                .await;
            self.check(cancel)?;
            match catalog {
                Err(error @ HostError::Cancelled(_)) => return Err(error),
                Ok(Some(mut catalog)) => {
                    catalog.apply_startup_limits(limits.0, limits.1);
                    if catalog.selectable(model_id).is_some() {
                        return Ok(ModelId {
                            provider_id: effective.provider_id,
                            model_id: model_id.into(),
                        });
                    }
                }
                Err(error) => catalog_error = Some(error),
                Ok(None) => {}
            }
        }
        let mut matches = Vec::new();
        let providers = self
            .candidate_provider_ids(Some(model_id.to_owned()), cancel)
            .await?;
        for provider_id in providers {
            let catalog = self
                .catalog_target(
                    provider_id.clone(),
                    model_id.to_owned(),
                    selection_scope
                        .and_then(|scope| self.scoped_route_destination(scope, &provider_id)),
                    cancel,
                )
                .await;
            self.check(cancel)?;
            let mut catalog = match catalog {
                Ok(Some(catalog)) => catalog,
                Err(error @ HostError::Cancelled(_)) => return Err(error),
                Err(error) => {
                    catalog_error.get_or_insert(error);
                    continue;
                }
                Ok(None) => continue,
            };
            catalog.apply_startup_limits(limits.0, limits.1);
            if catalog.selectable(model_id).is_some() {
                matches.push(ModelId {
                    provider_id,
                    model_id: model_id.into(),
                });
            }
        }
        match matches.len() {
            1 => Ok(matches.remove(0)),
            0 => {
                let message = "Model is unavailable; configure its Provider or supply a direct startup connection";
                Err(failure(match catalog_error {
                    Some(error) => format!("{message}; catalog error: {error}"),
                    None => message.to_owned(),
                }))
            }
            _ => Err(failure(
                "Model ID is ambiguous; specify --provider or a direct startup connection",
            )),
        }
    }

    pub(crate) fn startup_connection(
        &self,
        source: &StartupConnectionSource,
    ) -> Result<HttpModelConnection, HostError> {
        self.startup.lock().unwrap().connections.get(&source.id)
            .filter(|binding| binding.source == *source)
            .map(|binding| binding.connection.clone())
            .ok_or_else(|| failure("Temporary model connection is not bound; resume with the matching DIM_BASE_URL, DIM_API_FORMAT and credentials"))
    }

    pub(crate) fn retain_startup(
        self: &Arc<Self>,
        session: &Session,
        model: &ModelSelection,
    ) -> Result<(), HostError> {
        let Some(source) = model
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.startup.as_ref())
            .and_then(|startup| startup.connection.as_ref())
        else {
            return Ok(());
        };
        {
            let mut bindings = self.startup.lock().unwrap();
            let binding = bindings
                .connections
                .get(&source.id)
                .filter(|binding| binding.source == *source)
                .ok_or_else(|| failure("Temporary model connection is not bound"))?;
            let scoped = binding.scope.is_some();
            let connection = binding.connection.clone();
            bindings
                .owners
                .entry(source.id.clone())
                .or_default()
                .insert(session.id().to_owned());
            for branch in lines(session)
                .unwrap_or_default()
                .into_iter()
                .filter(|_| !scoped)
            {
                if let Ok(Some(state)) =
                    session.get::<dim_agent_capabilities::prompt_state::PromptSnapshot>(&branch.id)
                    && let Some(previous) = state
                        .configuration
                        .as_ref()
                        .filter(|model| {
                            super::scoped_routes::logical_provider(model.metadata.as_ref())
                                .is_none()
                        })
                        .and_then(|model| model.metadata.as_ref())
                        .and_then(|metadata| metadata.startup.as_ref())
                        .and_then(|startup| startup.connection.as_ref())
                    && same_destination(previous, source)
                {
                    bindings
                        .connections
                        .entry(previous.id.clone())
                        .or_insert_with(|| Binding {
                            source: previous.clone(),
                            connection: connection.clone(),
                            scope: None,
                        });
                    bindings
                        .owners
                        .entry(previous.id.clone())
                        .or_default()
                        .insert(session.id().to_owned());
                }
            }
        }
        self.watch_startup(session.clone());
        Ok(())
    }

    pub(super) fn restore_startup(self: &Arc<Self>, session: Session) {
        let mut bindings = self.startup.lock().unwrap();
        for branch in lines(&session).unwrap_or_default() {
            if let Ok(Some(state)) =
                session.get::<dim_agent_capabilities::prompt_state::PromptSnapshot>(&branch.id)
                && let Some(source) = state
                    .configuration
                    .as_ref()
                    .and_then(|model| model.metadata.as_ref())
                    .and_then(|metadata| metadata.startup.as_ref())
                    .and_then(|startup| startup.connection.as_ref())
            {
                bindings
                    .owners
                    .entry(source.id.clone())
                    .or_default()
                    .insert(session.id().to_owned());
            }
        }
        drop(bindings);
        self.watch_startup(session);
    }

    pub(super) fn watch_startup(self: &Arc<Self>, session: Session) {
        let id = session.id().to_owned();
        let generation = uuid::Uuid::new_v4();
        {
            let mut bindings = self.startup.lock().unwrap();
            if !bindings.owners.values().any(|owners| owners.contains(&id)) {
                return;
            }
            bindings.watched.insert(id.clone(), generation);
        }
        let owner = self.clone();
        self.tasks.spawn(async move {
            tokio::select! {
                _ = owner.stop.cancelled() => {}
                _ = session.closed() => {
                    let mut bindings = owner.startup.lock().unwrap();
                    if bindings.watched.get(&id) == Some(&generation) {
                        bindings.watched.remove(&id);
                        if !session.is_unloading() { bindings.forget(&id); }
                    }
                }
            }
        });
    }

    pub(super) fn forget_startup(&self, session_id: &str) {
        let mut bindings = self.startup.lock().unwrap();
        bindings.watched.remove(session_id);
        bindings.forget(session_id);
    }
}

impl StartupBindings {
    fn forget(&mut self, session_id: &str) {
        self.owners.retain(|id, owners| {
            owners.remove(session_id);
            if owners.is_empty() {
                self.connections.remove(id);
                false
            } else {
                true
            }
        });
    }
}
