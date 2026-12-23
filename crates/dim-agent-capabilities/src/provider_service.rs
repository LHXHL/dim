use crate::host::{
    CancelledFn, HostError, HostErrorKind, HostFuture, ModelDecisionReply, ModelDecisionRequest,
    ModelPortError, ModelStopReason, RealtimeDeclaration,
};
use dim_agent_types::{
    ModalityModelSnapshot, ModelCapabilitySnapshot, ModelConfiguration, ModelId,
    ModelPreferenceUpdate, ModelPreferences, ModelProtocol, ModelRequest, ModelSelection, Usage,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreferencesRequest {
    pub current: ModelConfiguration,
    pub update: ModelPreferenceUpdate,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectableRequest {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvokeMode {
    Once,
    Dialogue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InvokeRequest {
    pub request: ModelRequest,
    pub mode: InvokeMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvokeReply {
    pub text: String,
    pub stop_reason: ModelStopReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdoptStartupRequest {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdoptStartupAdopted {
    pub session_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub generation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdoptStartupReply {
    pub model: ModelSelection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_window_elevation: Option<AutoCompactWindowElevation>,
    pub adopted: AdoptStartupAdopted,
}

pub type AdoptStartupFn = Arc<
    dyn Fn(
            ModelSelection,
        ) -> rutis::host::BoxFuture<'static, Result<AdoptStartupAdopted, ModelPortError>>
        + Send
        + Sync,
>;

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaRouteRequest {
    pub target: ModelId,
    pub operation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaRouteReply {
    pub protocol: ModelProtocol,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realtime: Option<RealtimeDeclaration>,
    pub credential_owner: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialRequest {
    pub target: ModelId,
    pub operation: String,
}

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
    fn decide(
        &self,
        request: ModelDecisionRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelDecisionReply> {
        let _ = (request, cancel);
        Box::pin(async { Err(unsupported("decide")) })
    }
    fn adopt_startup(
        &self,
        request: AdoptStartupRequest,
        adopt: AdoptStartupFn,
        cancel: CancellationToken,
    ) -> rutis::host::BoxFuture<'_, Result<AdoptStartupReply, ModelPortError>> {
        let _ = (request, adopt, cancel);
        Box::pin(async { Err(ModelPortError::from(unsupported("adoptStartup"))) })
    }
    fn retain_startup(
        &self,
        request: RetainStartupRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ()> {
        let _ = (request, cancel);
        Box::pin(async { Err(unsupported("retainStartup")) })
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

pub use crate::host::cancelled_on;

fn unsupported(operation: &str) -> HostError {
    HostError::classified(
        crate::host::HostErrorKind::Unsupported,
        format!("This model owner does not serve {operation}"),
    )
}

#[derive(Clone)]
pub struct ProviderService(Arc<dyn ProviderOperations>);

impl ProviderService {
    pub fn new(operations: Arc<dyn ProviderOperations>) -> Self {
        Self(operations)
    }
}

#[rutis::service(name = "providerService")]
impl ProviderService {
    pub async fn resolve(&self, request: ResolveRequest) -> Result<ModelSelection, ModelPortError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0
            .resolve(request, cancel)
            .await
            .map_err(ModelPortError::from)
    }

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

    pub async fn decide(
        &self,
        request: ModelDecisionRequest,
        cancelled: CancelledFn,
    ) -> Result<ModelDecisionReply, ModelPortError> {
        if request.questions.is_empty() {
            return Err(ModelPortError::from(HostError::classified(
                HostErrorKind::InvalidRequest,
                "Decision request must include at least one question",
            )));
        }
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        crate::host::call_until_cancelled(cancelled, cancel.clone(), self.0.decide(request, cancel))
            .await
            .map_err(ModelPortError::from)
    }

    pub async fn adopt_startup<F>(
        &self,
        request: AdoptStartupRequest,
        adopt: F,
    ) -> Result<AdoptStartupReply, ModelPortError>
    where
        F: Fn(
                ModelSelection,
            )
                -> rutis::host::BoxFuture<'static, Result<AdoptStartupAdopted, ModelPortError>>
            + Send
            + Sync
            + 'static,
    {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0.adopt_startup(request, Arc::new(adopt), cancel).await
    }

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

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartupInput {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub connection: Option<StartupConnectionInput>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub context_window: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub max_output_tokens: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub auto_compact_window: Option<AutoCompactWindow>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartupConnectionInput {
    pub api_format: ModelProtocol,
    pub base_url: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub api_key: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_non_null"
    )]
    pub auth_token: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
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

#[derive(Clone, Debug, Deserialize, Serialize)]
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

#[derive(Clone, Copy, Debug)]
pub struct CompactPercent(f64);

impl CompactPercent {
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
