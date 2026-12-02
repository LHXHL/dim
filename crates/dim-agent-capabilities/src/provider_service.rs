//! The `providerService` data face: every operation a model owner serves.
//!
//! One owner answers for a profile: Provider in the product profile,
//! ConfiguredModels in the API-key profile. Execution belongs to that owner
//! and credentials never leave it; a consumer asks for a resolved selection,
//! a candidate snapshot, one invocation, a startup admission or a media
//! route. The caller names the target and the operation, never a connection.
use crate::host::{CancelledFn, HostError, HostFuture, ModelPortError, RealtimeDeclaration};
use dim_agent_types::{
    ModalityModelSnapshot, ModelCapabilitySnapshot, ModelConfiguration, ModelId,
    ModelPreferenceUpdate, ModelPreferences, ModelProtocol, ModelRequest, ModelSelection,
    ModelStopReason, Usage,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The `resolve` request: the model the caller names, if any, and the
/// directory a project's configuration is read from.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolveRequest {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub explicit: Option<ModelId>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub cwd: Option<String>,
}

/// The `preferences` request: the adopted configuration and the per-field
/// patch a client asked for. A cleared field takes the model's declared value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreferencesRequest {
    pub current: ModelConfiguration,
    pub update: ModelPreferenceUpdate,
}

/// The `selectable` request; it names no target.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectableRequest {}

/// The `selectable` reply: one snapshot of what execution would accept, the
/// target it resolves to when the caller names none, and the models a
/// non-conversational use could select.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectableReply {
    pub models: Vec<ModelCapabilitySnapshot>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub default: Option<ModelId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modality: Vec<ModalityModelSnapshot>,
}

/// How one invocation treats retries and model replacement (`report` needs a
/// single paid request; a dialogue retries under the product policy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvokeMode {
    /// One request, no retry, no replacement model; a rejected credential is
    /// still recovered once with the same request.
    Once,
    /// The product retry and credential-recovery policy.
    Dialogue,
}

/// The `invoke` request: a complete model request and the mode it runs in.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InvokeRequest {
    pub request: ModelRequest,
    pub mode: InvokeMode,
}

/// The `invoke` reply: the collected text, its stop reason and usage.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvokeReply {
    pub text: String,
    pub stop_reason: ModelStopReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// The target a startup admission names; both absent means the stored
/// selection or the first candidate.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartupTarget {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub provider: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub model_id: Option<String>,
}

/// The `prepareStartup` request: a startup model, its declarations and the
/// configuration a resumed Session already carries.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrepareStartupRequest {
    pub target: StartupTarget,
    pub cwd: String,
    #[serde(default)]
    pub preferences: ModelPreferences,
    #[serde(default)]
    pub input: StartupInput,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub current: Option<ModelConfiguration>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub selection_scope: Option<String>,
}

/// The `prepareStartup` reply: the model to adopt and the admission a Session
/// must retain (or release) once creation settles.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareStartupReply {
    pub model: ModelSelection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admission_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_window_elevation: Option<AutoCompactWindowElevation>,
}

/// The `retainStartup` request: the generation that adopted `model` keeps the
/// startup connection until the caller releases it or the Session ends.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetainStartupRequest {
    pub session_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub generation: Option<String>,
    pub model: ModelSelection,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub admission_id: Option<String>,
}

/// The `releaseStartup` request: give up an admission the caller did not
/// retain (a failed Session creation or an unloaded caller).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseStartupRequest {
    pub admission_id: String,
}

/// The `mediaRoute` request: the target and the `<category>.<operation>` a
/// non-conversational use serves.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaRouteRequest {
    pub target: ModelId,
    pub operation: String,
}

/// The route facts a media adapter needs; it carries no credential value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaRouteReply {
    pub protocol: ModelProtocol,
    /// The model id the route sends to the provider.
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realtime: Option<RealtimeDeclaration>,
    /// The owner that answers this route's `credential` operation.
    pub credential_owner: String,
}

/// The `credential` request: the same target and operation a media route was
/// resolved for.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialRequest {
    pub target: ModelId,
    pub operation: String,
}

/// A route's credential value with its generation. The value is an answer,
/// not a handle: the caller releases nothing, and a rejected generation never
/// signs out its successor.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialReply {
    pub generation: String,
    pub protocol: Option<ModelProtocol>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

impl std::fmt::Debug for CredentialReply {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CredentialReply")
            .field("generation", &self.generation)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("header_names", &self.headers.keys().collect::<Vec<_>>())
            .field("bearer", &self.bearer.is_some())
            .field("api_key", &self.api_key.is_some())
            .finish()
    }
}

/// Every operation one model owner serves. Rust callers use the face's
/// methods, which delegate here; a part of another language calls the same
/// operation by name.
pub trait ProviderOperations: Send + Sync + 'static {
    fn resolve(
        &self,
        request: ResolveRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelSelection>;
    fn preferences(
        &self,
        request: PreferencesRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelSelection>;
    fn selectable(
        &self,
        request: SelectableRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, SelectableReply>;
    fn invoke(
        &self,
        request: InvokeRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, InvokeReply>;
    fn prepare_startup(
        &self,
        request: PrepareStartupRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, PrepareStartupReply> {
        let _ = (request, cancel);
        Box::pin(async { Err(unsupported("prepareStartup")) })
    }
    fn retain_startup(
        &self,
        request: RetainStartupRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ()> {
        let _ = (request, cancel);
        Box::pin(async { Err(unsupported("retainStartup")) })
    }
    fn release_startup(
        &self,
        request: ReleaseStartupRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ()> {
        let _ = (request, cancel);
        Box::pin(async { Err(unsupported("releaseStartup")) })
    }
    fn media_route(
        &self,
        request: MediaRouteRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, MediaRouteReply> {
        let _ = (request, cancel);
        Box::pin(async { Err(unsupported("mediaRoute")) })
    }
    fn credential(
        &self,
        request: CredentialRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, CredentialReply> {
        let _ = (request, cancel);
        Box::pin(async { Err(unsupported("credential")) })
    }
}

/// The caller's cancellation as the face takes it: the function completes
/// when `token` is cancelled.
pub fn cancelled_by(token: CancellationToken) -> CancelledFn {
    std::sync::Arc::new(move || {
        let token = token.clone();
        Box::pin(async move {
            token.cancelled().await;
            Ok(())
        })
    })
}

fn unsupported(operation: &str) -> HostError {
    HostError::classified(
        crate::host::HostErrorKind::Unsupported,
        format!("This model owner does not serve {operation}"),
    )
}

/// The `providerService` face: one owner's operations behind the name every
/// profile serves.
#[derive(Clone)]
pub struct ProviderService(Arc<dyn ProviderOperations>);

impl ProviderService {
    /// Binds an owner as the face's implementation.
    pub fn new(operations: Arc<dyn ProviderOperations>) -> Self {
        Self(operations)
    }
}

#[rutis::service(name = "providerService")]
impl ProviderService {
    /// The model one request resolves to, with the model's declared
    /// defaults: a consumer never inherits a person's chat preference.
    pub async fn resolve(&self, request: ResolveRequest) -> Result<ModelSelection, ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0
            .resolve(request, cancel)
            .await
            .map_err(ModelPortError::from)
    }

    /// Applies a preference patch to the adopted model without reselecting
    /// defaults.
    pub async fn preferences(
        &self,
        request: PreferencesRequest,
    ) -> Result<ModelSelection, ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0
            .preferences(request, cancel)
            .await
            .map_err(ModelPortError::from)
    }

    /// One snapshot of the candidates, the target a request with no explicit
    /// model resolves to, and the models a non-conversational use could
    /// select.
    pub async fn selectable(
        &self,
        request: SelectableRequest,
    ) -> Result<SelectableReply, ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0
            .selectable(request, cancel)
            .await
            .map_err(ModelPortError::from)
    }

    /// Runs one complete model request under the mode's retry policy. The
    /// caller's `cancelled` completes when it stops waiting; the owner then
    /// cancels and settles the call.
    pub async fn invoke(
        &self,
        request: InvokeRequest,
        cancelled: CancelledFn,
    ) -> Result<InvokeReply, ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        crate::host::call_until_cancelled(cancelled, cancel.clone(), self.0.invoke(request, cancel))
            .await
            .map_err(ModelPortError::from)
    }

    /// Resolves a startup model and admits its Session-only declarations,
    /// returning the admission the caller retains or releases.
    pub async fn prepare_startup(
        &self,
        request: PrepareStartupRequest,
    ) -> Result<PrepareStartupReply, ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0
            .prepare_startup(request, cancel)
            .await
            .map_err(ModelPortError::from)
    }

    /// Keeps a startup admission for the Session generation that adopted it.
    pub async fn retain_startup(
        &self,
        request: RetainStartupRequest,
    ) -> Result<(), ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0
            .retain_startup(request, cancel)
            .await
            .map_err(ModelPortError::from)
    }

    /// Gives up a startup admission the caller did not retain.
    pub async fn release_startup(
        &self,
        request: ReleaseStartupRequest,
    ) -> Result<(), ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0
            .release_startup(request, cancel)
            .await
            .map_err(ModelPortError::from)
    }

    /// The route a non-conversational call uses, without its credential.
    pub async fn media_route(
        &self,
        request: MediaRouteRequest,
    ) -> Result<MediaRouteReply, ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0
            .media_route(request, cancel)
            .await
            .map_err(ModelPortError::from)
    }

    /// The route's credential value and generation.
    pub async fn credential(
        &self,
        request: CredentialRequest,
    ) -> Result<CredentialReply, ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0
            .credential(request, cancel)
            .await
            .map_err(ModelPortError::from)
    }
}

/// The startup declarations a Session may carry on top of its model.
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

/// A direct startup connection. Its credential fields are redacted from
/// `Debug` and validated by the owner that admits it.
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

/// A startup's auto-compaction window, as the caller wrote it.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum AutoCompactWindow {
    Auto(AutoWindow),
    Percent(CompactPercent),
    Tokens(u64),
}

/// The shaping floor's effect on a startup's auto-compaction window: the
/// parameter as it was requested and the tokens in force after the floor.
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
/// capacity, such as `"40%"`. Zero and values above 100 are invalid.
#[derive(Clone, Copy, Debug)]
pub struct CompactPercent(f64);

impl CompactPercent {
    /// The tokens this percentage of `context_window` is.
    pub fn tokens(self, context_window: u64) -> u64 {
        dim_agent_types::compaction_settings::compact_window_percent_tokens(self.0, context_window)
    }
}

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

fn optional_non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}
