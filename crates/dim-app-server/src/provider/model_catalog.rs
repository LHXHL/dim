mod id;
pub(crate) mod name_inputs;
mod tokens;

use self::id::{Lookup, variants};
use dim_agent_types::ModelProtocol;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

pub use dim_agent_types::{
    CatalogCapabilities, ModelCapabilities, ModelReasoning, ModelServiceTier, ReasoningBudget,
    ReasoningOff,
};

pub(crate) mod source;
use source::CatalogData;

include!(concat!(env!("OUT_DIR"), "/catalog.rs"));

fn bundled_model(bytes: &[u8]) -> ModelEntry {
    #[cfg(feature = "testing")]
    crate::provider::read_work::update(|work| work.source_payloads += 1);
    bundled_record(bytes)
}

fn bundled_record<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> T {
    use std::io::Read as _;
    let mut decoded = Vec::with_capacity(bytes.len().saturating_mul(3));
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut decoded)
        .expect("checked-in bundled catalog records decompress");
    serde_json::from_slice(&decoded).expect("checked-in bundled catalog records deserialize")
}
const REASONING_OFF: &str = include_str!("../../resources/reasoning-off-overrides.json");

pub const MAX_MODEL_TOKENS: u64 = dim_agent_types::JS_MAX_SAFE_INTEGER;

#[derive(Debug, thiserror::Error)]
pub enum ProjectionError {
    #[error("invalid bundled model catalog: {0}")]
    Catalog(#[from] serde_json::Error),
    #[error("model descriptor requires a non-empty id")]
    MissingModelId,
    #[error("model descriptor must be an object")]
    InvalidDescriptor,
    #[error("model limits must be positive safe JSON integers")]
    InvalidLimits,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelSource {
    Builtin,
    Custom,
    Oauth,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelEntry {
    pub model_id: String,
    pub display_name: String,
    pub status: ModelStatus,
    pub capabilities: CatalogCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_guide_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<ModelMetadata>,
    #[serde(default, skip_serializing_if = "omitted_when_false")]
    pub normalized_override: bool,
}

impl ModelEntry {
    pub(crate) fn codex_context_window_ceiling(&self) -> Option<u64> {
        self.metadata
            .as_ref()?
            .raw
            .get("max_context_window")?
            .as_u64()
    }

    pub(crate) fn resolve_service_tier(&mut self, protocol: Option<ModelProtocol>) {
        let adoptable = protocol.is_some_and(expresses_service_tier)
            && self.capabilities.missing_limits().is_empty();
        let Some(metadata) = self.metadata.as_mut() else {
            return;
        };
        let Some(tier) = metadata.service_tier.take() else {
            return;
        };
        metadata.service_tier = Some(if adoptable {
            tier.usable()
        } else {
            ModelServiceTier::unavailable()
        });
    }

    pub(crate) fn restore_service_tier(&mut self) {
        let Some(metadata) = self.metadata.as_mut() else {
            return;
        };
        if let Some(declared) = service_tier(None, &metadata.raw) {
            metadata.service_tier = Some(declared);
        }
    }
}

fn expresses_service_tier(protocol: ModelProtocol) -> bool {
    matches!(
        protocol,
        ModelProtocol::OpenaiChat
            | ModelProtocol::OpenaiResponses
            | ModelProtocol::OpenaiCompatible
    )
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelEdit {
    pub display_name: Option<String>,
    pub context_window: Option<std::num::NonZeroU64>,
    pub max_output_tokens: Option<std::num::NonZeroU64>,
    pub input_limits: Option<dim_agent_types::ModelInputLimits>,
    pub tool_calling: Option<bool>,
    pub vision: Option<bool>,
    pub reasoning: Option<ReasoningEdit>,
    pub modality_capabilities: Option<Vec<String>>,
    #[serde(default, deserialize_with = "dim_agent_types::optional_non_null")]
    pub endpoint: Option<FieldUpdate<NewApiEndpoint>>,
    #[serde(default, deserialize_with = "dim_agent_types::optional_non_null")]
    pub alias: Option<FieldUpdate<String>>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub enum FieldUpdate<T> {
    Set { value: T },
    Clear,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReasoningEdit {
    pub supported: bool,
    pub effort_options: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelStatus {
    #[default]
    Active,
    Beta,
    Deprecated,
    Unavailable,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<RateLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ModelReasoning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<ModelServiceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_strategy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_match_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identification: Option<ModelIdentification>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capability_override_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub raw: Map<String, Value>,
}

fn omitted_when_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelIdentification {
    pub rule: String,
    pub narrowed_by_display_name: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<CandidateId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filled: Vec<FilledLimit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateId {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilledLimit {
    pub field: String,
    pub value: u64,
    pub provider_id: String,
    pub model_id: String,
    pub rule: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPricing {
    pub input_token_price: Option<f64>,
    pub output_token_price: Option<f64>,
    pub currency: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimit {
    pub requests_per_minute: Option<u64>,
    pub tokens_per_minute: Option<u64>,
}
#[derive(Clone, Debug, Default)]
pub struct ProviderProjection {
    pub provider_id: String,
    pub source: Option<ModelSource>,
    pub models: Vec<ModelEntry>,
    pub admitted_defaults: bool,
    pub context_window_override: Option<u64>,
    pub glued_prefix: Option<String>,
    pub model_aliases: std::collections::BTreeMap<String, String>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextWindowFallback {
    window: u64,
    #[serde(default, deserialize_with = "compile_patterns")]
    model_id_patterns: Vec<Regex>,
}

fn compile_patterns<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Regex>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .into_iter()
        .map(|pattern| Regex::new(&pattern).map_err(serde::de::Error::custom))
        .collect()
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogMetadata {
    context_window_override: Option<u64>,
    context_window_fallback: Option<ContextWindowFallback>,
    pub(crate) remote_model_list: Option<bool>,
    #[serde(default)]
    reasoning_off_overrides: bool,
    role: Option<ProviderRole>,
    #[serde(default)]
    plan: bool,
    vendor_namespace: Option<String>,
    pub(crate) raw: Option<CatalogRawMetadata>,
    #[serde(default)]
    chat_unavailable: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderRole {
    Vendor,
    Aggregator,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogRawMetadata {
    #[serde(default)]
    pub(crate) endpoint_type_by_model: std::collections::BTreeMap<String, NewApiEndpoint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NewApiEndpoint {
    Openai,
    OpenaiResponse,
    OpenaiResponseCompact,
    OpenaiAlphaSearch,
    Anthropic,
    Gemini,
    JinaRerank,
    ImageGeneration,
    Embeddings,
    #[serde(alias = "video-generation")]
    OpenaiVideo,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogFile {
    providers: Vec<CatalogProvider>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogProvider {
    pub provider_id: String,
    pub display_name: String,
    pub driver_kind: String,
    pub default_base_url: Option<String>,
    pub auth: CatalogAuth,
    pub models: Vec<ModelEntry>,
    #[serde(default)]
    pub(crate) metadata: Option<CatalogMetadata>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogAuth {
    #[serde(rename = "type")]
    pub kind: String,
    pub header_name: Option<String>,
    #[serde(default)]
    pub prefix: String,
}

#[derive(Deserialize)]
struct OffFile {
    providers: HashMap<String, OffProvider>,
}
#[derive(Deserialize)]
struct OffProvider {
    models: std::collections::BTreeMap<String, OffModel>,
}
#[derive(Deserialize)]
struct OffModel {
    reasoning: OffReasoning,
}
#[derive(Deserialize)]
struct OffReasoning {
    off: Option<ReasoningOff>,
}

pub struct BundledCatalog {
    data: Option<&'static CatalogData>,
    providers: Vec<CatalogProvider>,
    by_provider: HashMap<String, usize>,
    ids: id::IdIndex,
}

fn same_destination(configured: &str, bundled: Option<&str>) -> bool {
    bundled.is_some_and(|bundled| configured.trim_end_matches('/') == bundled.trim_end_matches('/'))
}

impl BundledCatalog {
    pub fn load() -> Result<Self, ProjectionError> {
        Ok(Self {
            data: Some(&DATA),
            providers: Vec::new(),
            by_provider: HashMap::new(),
            ids: id::IdIndex::new(&[]),
        })
    }

    pub fn from_value(value: Value) -> Result<Self, ProjectionError> {
        let mut file: CatalogFile = serde_json::from_value(value)?;
        for provider in &mut file.providers {
            for model in &mut provider.models {
                drop_undeclared_limits(model);
            }
        }
        let by_provider = file
            .providers
            .iter()
            .enumerate()
            .map(|(i, p)| (p.provider_id.clone(), i))
            .collect();
        Ok(Self {
            data: None,
            ids: id::IdIndex::new(&file.providers),
            providers: file.providers,
            by_provider,
        })
    }

    fn reasoning_overrides() -> Result<HashMap<(String, String), ReasoningOff>, ProjectionError> {
        let off_file: OffFile = serde_json::from_str(REASONING_OFF)?;
        let mut result = HashMap::new();
        for (provider, overrides) in off_file.providers {
            for (model, entry) in overrides.models {
                if let Some(off) = entry.reasoning.off {
                    for variant in variants(&model) {
                        result.insert((provider.clone(), variant), off.clone());
                    }
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn fingerprint(&self, id: &str) -> Option<&'static str> {
        self.data?.provider_named(id).map(|p| p.fingerprint)
    }

    pub(crate) fn image(&self) -> &'static [u8] {
        DATA.bytes
    }

    pub(crate) fn source(&self) -> &CatalogData {
        &DATA
    }

    pub(crate) fn revision(&self) -> &'static str {
        REVISION
    }

    pub fn provider_ids(&self) -> impl Iterator<Item = &str> {
        self.data
            .into_iter()
            .flat_map(|data| data.providers().map(|p| p.id))
            .chain(self.providers.iter().map(|p| p.provider_id.as_str()))
    }

    pub fn model(&self, provider_id: &str, model_id: &str) -> Option<ModelEntry> {
        if let Some(data) = self.data {
            let row = data.model(
                data.matching(&format!("t\0{provider_id}\0{model_id}"))
                    .next()?,
            );
            let mut entry: ModelEntry = bundled_model(row.bytes);
            drop_undeclared_limits(&mut entry);
            Some(entry)
        } else {
            self.providers[*self.by_provider.get(provider_id)?]
                .models
                .iter()
                .find(|m| m.model_id == model_id)
                .cloned()
        }
    }

    pub fn bundled_models(&self, provider_id: &str) -> Option<Vec<ModelEntry>> {
        if let Some(data) = self.data {
            let provider = data.provider_named(provider_id)?;
            Some(
                (provider.first..provider.end)
                    .map(|i| data.model(i))
                    .map(|row| {
                        let mut entry: ModelEntry = bundled_model(row.bytes);
                        drop_undeclared_limits(&mut entry);
                        entry
                    })
                    .collect(),
            )
        } else {
            Some(
                self.providers[*self.by_provider.get(provider_id)?]
                    .models
                    .clone(),
            )
        }
    }

    pub(crate) fn bundled_model_count(&self, provider_id: &str) -> Option<usize> {
        if let Some(data) = self.data {
            let provider = data.provider_named(provider_id)?;
            Some((provider.first..provider.end).len())
        } else {
            Some(
                self.providers[*self.by_provider.get(provider_id)?]
                    .models
                    .len(),
            )
        }
    }

    pub fn providers(&self) -> impl Iterator<Item = CatalogProvider> + '_ {
        self.provider_ids()
            .map(|id| self.provider(id).expect("a catalog provider id"))
    }

    pub fn provider(&self, provider_id: &str) -> Option<CatalogProvider> {
        let mut provider = self.provider_header(provider_id)?;
        provider.models = self.bundled_models(provider_id)?;
        Some(provider)
    }

    pub(crate) fn provider_header(&self, provider_id: &str) -> Option<CatalogProvider> {
        if let Some(data) = self.data {
            Some(bundled_record(data.provider_named(provider_id)?.bytes))
        } else {
            let mut provider = self.providers[*self.by_provider.get(provider_id)?].clone();
            provider.models.clear();
            Some(provider)
        }
    }

    pub fn role(&self, provider_id: &str) -> Option<ProviderRole> {
        self.provider_header(provider_id)?.metadata.as_ref()?.role
    }

    pub(crate) fn chat_unavailable(
        &self,
        provider_id: &str,
        destination: &str,
    ) -> BTreeSet<String> {
        let Some(provider) = self.provider_header(provider_id) else {
            return BTreeSet::new();
        };
        if !same_destination(destination, provider.default_base_url.as_deref()) {
            return BTreeSet::new();
        }
        provider
            .metadata
            .map(|metadata| metadata.chat_unavailable)
            .unwrap_or_default()
    }

    pub fn is_plan(&self, provider_id: &str) -> Option<bool> {
        Some(self.provider_header(provider_id)?.metadata.as_ref()?.plan)
    }

    pub fn vendor_namespace(&self, provider_id: &str) -> Option<String> {
        self.provider_header(provider_id)?
            .metadata?
            .vendor_namespace
    }

    pub fn project(
        &self,
        provider: &ProviderProjection,
        descriptor: &Value,
    ) -> Result<ModelEntry, ProjectionError> {
        let value = descriptor;
        let original = value
            .as_object()
            .ok_or(ProjectionError::InvalidDescriptor)?;
        let id = string(original.get("id"))
            .ok_or(ProjectionError::MissingModelId)?
            .to_owned();
        let input = value
            .as_object()
            .ok_or(ProjectionError::InvalidDescriptor)?;
        let mut entry = descriptor_entry(&provider.provider_id, &id, input)?;
        let explicit = entry
            .metadata
            .as_ref()
            .map(|m| m.capability_override_fields.clone())
            .unwrap_or_default();
        let kind = entry_kind(&entry);
        let identified = self.identify(provider, &id, kind.as_deref());
        let identification = Self::identification_record(&identified, &explicit);
        if let Ok(Some(found_lookup)) = identified {
            let pid = found_lookup.provider_id.clone();
            let found = found_lookup.entry;
            let strategy = found_lookup.strategy;
            let score = found_lookup.score;
            entry = merge_entry(entry, &found, &explicit);
            let declared = input.get("capabilities").and_then(Value::as_object);
            macro_rules! inherit_capability {
                ($json:literal, $field:ident) => {
                    if input.get($json).is_none()
                        && declared.is_none_or(|value| !value.contains_key($json))
                    {
                        entry.capabilities.$field = found.capabilities.$field;
                    }
                };
            }
            inherit_capability!("toolCalling", tool_calling);
            inherit_capability!("streaming", streaming);
            inherit_capability!("structuredOutput", structured_output);
            inherit_capability!("vision", vision);
            inherit_capability!("audio", audio);
            entry.capabilities.modalities = effective_modalities(
                declared_modalities(input),
                &found.capabilities.modalities,
                declared_vision(input),
            );
            let metadata = entry.metadata.get_or_insert_default();
            metadata.metadata_source = Some(pid.clone());
            metadata.matched_provider_id = Some(pid);
            metadata.matched_model_id = Some(found.model_id.clone());
            metadata.match_strategy = Some(strategy);
            metadata.match_score = Some(score);
        } else {
            let metadata = entry.metadata.get_or_insert_default();
            metadata.metadata_source = Some("provider-default".into());
            metadata.match_strategy = Some("provider-default".into());
            metadata.metadata_match_reason = Some("no_unique_match".into());
        }
        entry.metadata.get_or_insert_default().identification = identification;
        self.apply_provider_rules(provider, &mut entry);
        if !limits_valid(&entry.capabilities) {
            return Err(ProjectionError::InvalidLimits);
        }
        Ok(entry)
    }

    fn identification_record(
        identified: &Result<Option<Lookup>, Vec<id::Candidate>>,
        declared: &[String],
    ) -> Option<ModelIdentification> {
        match identified {
            Ok(Some(found)) => Some(ModelIdentification {
                rule: found.rule.into(),
                narrowed_by_display_name: found.narrowed,
                candidates: Vec::new(),
                filled: adopted(found.suppliers.clone(), declared),
            }),
            Err(candidates) => Some(ModelIdentification {
                rule: "ambiguous".into(),
                narrowed_by_display_name: false,
                candidates: candidates
                    .iter()
                    .map(|candidate| CandidateId {
                        provider_id: candidate.provider_id.clone(),
                        model_id: candidate.model_id.clone(),
                    })
                    .collect(),
                filled: Vec::new(),
            }),
            Ok(None) => None,
        }
    }

    fn fill_from(found: &Lookup, model: &mut ModelEntry, needs: [bool; 2]) -> Vec<FilledLimit> {
        let mut filled = Vec::new();
        for (field, needs, value, own) in [
            (
                "contextWindow",
                needs[0],
                found.entry.capabilities.context_window,
                &mut model.capabilities.context_window,
            ),
            (
                "maxOutputTokens",
                needs[1],
                found.entry.capabilities.max_output_tokens,
                &mut model.capabilities.max_output_tokens,
            ),
        ] {
            let Some(value) = value.filter(|_| needs) else {
                continue;
            };
            *own = Some(value);
            let supplier = found
                .suppliers
                .iter()
                .find(|limit| limit.field == field && limit.value == value);
            filled.push(match supplier {
                Some(limit) => limit.clone(),
                None => FilledLimit {
                    field: field.into(),
                    value,
                    provider_id: found.provider_id.clone(),
                    model_id: found.entry.model_id.clone(),
                    rule: found.rule.to_owned(),
                },
            });
        }
        filled
    }

    fn record_filled(model: &mut ModelEntry, filled: Vec<FilledLimit>) {
        if filled.is_empty() {
            return;
        }
        let metadata = model.metadata.get_or_insert_default();
        match &mut metadata.identification {
            Some(identification) => identification.filled = filled,
            None => {
                metadata.identification = Some(ModelIdentification {
                    rule: "provider-exact".into(),
                    narrowed_by_display_name: false,
                    candidates: Vec::new(),
                    filled,
                })
            }
        }
    }

    fn fill_undeclared(&self, model: &mut ModelEntry, provider_id: &str) {
        let placeholder = id::is_placeholder(provider_id, model);
        let needs = [
            model.capabilities.context_window.is_none() || placeholder,
            model.capabilities.max_output_tokens.is_none() || placeholder,
        ];
        if !needs[0] && !needs[1] {
            return;
        }
        let kind = entry_kind(model);
        let Some(found) = self.lookup(
            &ProviderProjection::default(),
            &model.model_id,
            kind.as_deref(),
        ) else {
            return;
        };
        let filled = Self::fill_from(&found, model, needs);
        Self::record_filled(model, filled);
    }

    pub(crate) fn identify_entry(&self, provider: &ProviderProjection, entry: &mut ModelEntry) {
        let marked = entry
            .metadata
            .as_ref()
            .map(|metadata| metadata.capability_override_fields.clone())
            .unwrap_or_default();
        let kind = entry_kind(entry);
        let identified = self.identify(provider, &entry.model_id, kind.as_deref());
        entry.metadata.get_or_insert_default().identification =
            Self::identification_record(&identified, &marked);
        let needs = [
            !marked.iter().any(|name| name == "contextWindow"),
            !marked.iter().any(|name| name == "maxOutputTokens"),
        ];
        let filled = match identified {
            Ok(Some(found)) => {
                resolve_stored_modalities(entry, &found.entry.capabilities.modalities);
                let metadata = entry.metadata.get_or_insert_default();
                metadata.matched_provider_id = Some(found.provider_id.clone());
                metadata.matched_model_id = Some(found.entry.model_id.clone());
                metadata.match_strategy = Some(found.strategy.clone());
                metadata.match_score = Some(found.score);
                Self::fill_from(&found, entry, needs)
            }
            _ => {
                resolve_stored_modalities(entry, &[]);
                let metadata = entry.metadata.get_or_insert_default();
                metadata.matched_provider_id = None;
                metadata.matched_model_id = None;
                metadata.match_strategy = None;
                metadata.match_score = None;
                Vec::new()
            }
        };
        Self::record_filled(entry, filled);
    }

    pub fn effective_models(
        &self,
        provider: &ProviderProjection,
        defaults: &[ModelEntry],
        overrides: &[ModelEntry],
    ) -> Vec<ModelEntry> {
        let mut models = defaults
            .iter()
            .map(|model| {
                let mut model = model.clone();
                let kind = entry_kind(&model);
                let identified = self.identify(provider, &model.model_id, kind.as_deref());
                let identification = Self::identification_record(
                    &identified,
                    model
                        .metadata
                        .as_ref()
                        .map(|metadata| metadata.capability_override_fields.as_slice())
                        .unwrap_or_default(),
                );
                if let Ok(Some(found)) = identified {
                    let provider_id = found.provider_id.clone();
                    let strategy = found.strategy.clone();
                    let score = found.score;
                    let explicit = model
                        .metadata
                        .as_ref()
                        .map(|m| m.capability_override_fields.clone())
                        .unwrap_or_default();
                    model = merge_entry(model, &found.entry, &explicit);
                    resolve_stored_modalities(&mut model, &found.entry.capabilities.modalities);
                    let metadata = model.metadata.get_or_insert_default();
                    metadata.metadata_source = Some(provider_id.clone());
                    metadata.matched_provider_id = Some(provider_id.clone());
                    metadata.matched_model_id = Some(found.entry.model_id.clone());
                    metadata.match_strategy = Some(strategy);
                    metadata.match_score = Some(score);
                    metadata.metadata_match_reason = None;
                    model.metadata.get_or_insert_default().identification = identification;
                    self.fill_undeclared(&mut model, &provider_id);
                } else {
                    if let Some(supported) = model
                        .metadata
                        .as_ref()
                        .and_then(|metadata| metadata.reasoning.as_ref())
                        .map(|reasoning| reasoning.supported)
                    {
                        model.capabilities.reasoning = supported;
                    }
                    resolve_stored_modalities(&mut model, &[]);
                    model.metadata.get_or_insert_default().identification = identification;
                }
                self.apply_provider_rules(provider, &mut model);
                model
            })
            .collect::<Vec<_>>();
        for item in overrides {
            if let Some(pos) = models.iter().position(|m| m.model_id == item.model_id) {
                let base = &models[pos];
                let mut item = item.clone();
                infer_capability_edits(base, &mut item);
                let mut model = rebase_override(base, &item);
                self.identify_entry(provider, &mut model);
                if provider.provider_id == "openai-codex"
                    && let Some(maximum) = base.codex_context_window_ceiling()
                {
                    model
                        .metadata
                        .get_or_insert_default()
                        .raw
                        .insert("max_context_window".into(), maximum.into());
                    if let Some(window) = &mut model.capabilities.context_window {
                        *window = (*window).min(maximum);
                    }
                }
                models[pos] = model;
            } else {
                models.push(item.clone())
            }
        }
        if let Some(window) = provider.context_window_override {
            for model in &mut models {
                model.capabilities.context_window = Some(window);
            }
        }
        models
    }

    pub fn merge_visible_edit(&self, existing: &ModelEntry, edit: ModelEdit) -> ModelEntry {
        let mut model = existing.clone();
        if let Some(name) = edit.display_name {
            model.display_name = name;
        }
        if let Some(limits) = edit.input_limits {
            model.capabilities.input_limits = Some(limits);
            declare(&mut model, "inputLimits");
        }
        if let Some(tool_calling) = edit.tool_calling {
            model.capabilities.tool_calling = tool_calling;
            declare(&mut model, "toolCalling");
        }
        if let Some(vision) = edit.vision {
            model.capabilities.vision = vision;
            declare(&mut model, "vision");
        }
        for (field, value, target) in [
            (
                "contextWindow",
                edit.context_window,
                &mut model.capabilities.context_window,
            ),
            (
                "maxOutputTokens",
                edit.max_output_tokens,
                &mut model.capabilities.max_output_tokens,
            ),
        ] {
            let metadata = model.metadata.get_or_insert_default();
            let marked = metadata
                .capability_override_fields
                .iter()
                .any(|name| name == field);
            match value {
                Some(value) => {
                    *target = Some(value.get());
                    if !marked {
                        metadata.capability_override_fields.push(field.into());
                    }
                    if let Some(identification) = metadata.identification.as_mut() {
                        identification.filled.retain(|limit| limit.field != field);
                    }
                }
                None if !marked => *target = None,
                None => {}
            }
        }
        if let Some(reasoning) = edit.reasoning {
            model.capabilities.reasoning = reasoning.supported;
            let current = model
                .metadata
                .get_or_insert_default()
                .reasoning
                .get_or_insert_default();
            current.supported = reasoning.supported;
            current.effort_options = if reasoning.supported {
                reasoning.effort_options
            } else {
                None
            };
            declare(&mut model, "reasoning");
        }
        if let Some(capabilities) = edit.modality_capabilities {
            model.metadata.get_or_insert_default().raw.insert(
                "imageGeneration".into(),
                Value::Bool(capabilities.iter().any(|id| id == "image.generate")),
            );
            model.metadata.get_or_insert_default().raw.insert(
                "modalityCapabilities".into(),
                Value::Array(capabilities.into_iter().map(Value::String).collect()),
            );
            declare(&mut model, "modalityCapabilities");
        }
        model
    }

    pub fn fallback(
        &self,
        provider: &ProviderProjection,
        id: &str,
        kind: Option<&str>,
    ) -> Option<ModelEntry> {
        self.lookup(provider, id, kind).map(|found| found.entry)
    }

    fn apply_provider_rules(&self, provider: &ProviderProjection, entry: &mut ModelEntry) {
        let bundled = self.provider_header(&provider.provider_id);
        let metadata = bundled.as_ref().and_then(|p| p.metadata.as_ref());
        let override_window = provider
            .context_window_override
            .or_else(|| metadata.and_then(|m| m.context_window_override));
        if let Some(window) = override_window {
            entry.capabilities.context_window = Some(window);
        }
        let fallback = metadata.and_then(|m| m.context_window_fallback.as_ref());
        if let Some(fallback) = fallback
            && override_window.is_none()
            && fallback
                .model_id_patterns
                .iter()
                .any(|r| variants(&entry.model_id).iter().any(|id| r.is_match(id)))
        {
            entry.capabilities.context_window = Some(fallback.window);
        }
        let enabled = metadata.is_some_and(|m| m.reasoning_off_overrides);
        if enabled
            && entry
                .metadata
                .as_ref()
                .and_then(|m| m.reasoning.as_ref())
                .is_some_and(|r| r.supported && r.off.is_none())
            && let Some(off) = {
                let overrides =
                    Self::reasoning_overrides().expect("validated bundled reasoning overrides");
                variants(&entry.model_id).iter().find_map(|id| {
                    overrides
                        .get(&(provider.provider_id.clone(), id.clone()))
                        .cloned()
                })
            }
        {
            entry
                .metadata
                .as_mut()
                .unwrap()
                .reasoning
                .as_mut()
                .unwrap()
                .off = Some(off.clone());
        }
    }
}

fn adopted(suppliers: Vec<FilledLimit>, declared: &[String]) -> Vec<FilledLimit> {
    suppliers
        .into_iter()
        .filter(|limit| !declared.contains(&limit.field))
        .collect()
}

fn descriptor_entry(
    provider_id: &str,
    id: &str,
    input: &Map<String, Value>,
) -> Result<ModelEntry, ProjectionError> {
    let capabilities = input.get("capabilities").and_then(Value::as_object);
    let (context, output) = declared_limits(input);
    let reasoning_value = input.get("reasoning").or_else(|| {
        input
            .get("metadata")
            .and_then(|metadata| metadata.get("reasoning"))
    });
    let reasoning = project_reasoning(reasoning_value, declared_efforts(input))?;
    let mut caps = CatalogCapabilities::default();
    if let Some(v) = capabilities {
        apply_capabilities(&mut caps, v);
        if let Some(limits) = v.get("inputLimits") {
            caps.input_limits = Some(
                serde_json::from_value(limits.clone())
                    .map_err(|_| ProjectionError::InvalidLimits)?,
            );
        }
    }
    if let Some(v) = input.get("toolCalling").and_then(Value::as_bool) {
        caps.tool_calling = v;
    }
    if let Some(v) = input.get("vision").and_then(Value::as_bool) {
        caps.vision = v;
    }
    caps.modalities = effective_modalities(declared_modalities(input), &[], declared_vision(input));
    if let Some(r) = &reasoning {
        caps.reasoning = r.supported;
    }
    if let Some(v) = context {
        caps.context_window = Some(v);
    }
    if let Some(v) = output {
        caps.max_output_tokens = Some(v);
    }
    let mut raw = input
        .get("raw")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    raw.insert("id".into(), Value::String(id.into()));
    raw.insert("providerId".into(), Value::String(provider_id.into()));
    for field in ["name", "imageGeneration", "modalityCapabilities"] {
        if let Some(value) = input.get(field) {
            raw.insert(field.into(), value.clone());
        }
    }
    if let Some(capabilities) = input.get("modalityCapabilities").and_then(Value::as_array) {
        raw.insert(
            "imageGeneration".into(),
            Value::Bool(
                capabilities
                    .iter()
                    .any(|id| id.as_str() == Some("image.generate")),
            ),
        );
    }
    if input.get("imageGeneration") == Some(&Value::Bool(true))
        && !input.contains_key("modalityCapabilities")
    {
        raw.insert("type".into(), Value::String("image-generation".into()));
    }
    if let Some(field) = reasoning_value.and_then(|r| r.get("interleavedField")) {
        let interleaved = raw
            .entry("interleaved")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(interleaved) = interleaved.as_object_mut() {
            interleaved.insert("field".into(), field.clone());
        }
    }
    let pricing = pricing(&raw);
    let service_tier = service_tier(input.get("serviceTier"), &raw);
    let mut metadata = ModelMetadata {
        pricing,
        reasoning,
        service_tier,
        raw,
        ..Default::default()
    };
    if context.is_some() {
        metadata
            .capability_override_fields
            .push("contextWindow".into());
    }
    if output.is_some() {
        metadata
            .capability_override_fields
            .push("maxOutputTokens".into());
    }
    Ok(ModelEntry {
        model_id: id.into(),
        display_name: string(input.get("displayName"))
            .or_else(|| string(input.get("display_name")))
            .or_else(|| string(input.get("name")))
            .unwrap_or(id)
            .into(),
        status: input
            .get("status")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        capabilities: caps,
        model_guide_prompt: None,
        metadata: Some(metadata),
        normalized_override: false,
    })
}

fn merge_entry(mut current: ModelEntry, fallback: &ModelEntry, explicit: &[String]) -> ModelEntry {
    if current.display_name == current.model_id {
        current.display_name = fallback.display_name.clone();
    }
    if !explicit.iter().any(|x| x == "contextWindow") {
        current.capabilities.context_window = fallback.capabilities.context_window;
    }
    if !explicit.iter().any(|x| x == "maxOutputTokens") {
        current.capabilities.max_output_tokens = fallback.capabilities.max_output_tokens;
    }
    let cm = current.metadata.get_or_insert_default();
    if let Some(fm) = &fallback.metadata {
        if cm.description.is_none() {
            cm.description = fm.description.clone();
        }
        if cm.release_date.is_none() {
            cm.release_date = fm.release_date.clone();
        }
        if let Some(pricing) = &fm.pricing {
            let current = cm.pricing.get_or_insert_default();
            current.input_token_price = current.input_token_price.or(pricing.input_token_price);
            current.output_token_price = current.output_token_price.or(pricing.output_token_price);
            if current.currency.is_none() {
                current.currency = pricing.currency.clone();
            }
        }
        if let Some(rate_limit) = &fm.rate_limit {
            let current = cm.rate_limit.get_or_insert_default();
            current.requests_per_minute = current
                .requests_per_minute
                .or(rate_limit.requests_per_minute);
            current.tokens_per_minute = current.tokens_per_minute.or(rate_limit.tokens_per_minute);
        }
        cm.reasoning = match (&cm.reasoning, &fm.reasoning) {
            (Some(r), _) if !r.supported => Some(r.clone()),
            (Some(r), Some(f)) => {
                let mut n = r.clone();
                inherit_reasoning(&mut n, f);
                Some(n)
            }
            (None, f) => f.clone(),
            (r, _) => r.clone(),
        };
        match (&mut cm.service_tier, &fm.service_tier) {
            (Some(tier), Some(fallback)) if tier.supported && tier.options.is_empty() => {
                tier.options = fallback.options.clone();
                if tier.default.is_none() {
                    tier.default = fallback.default.clone();
                }
            }
            (None, fallback) => cm.service_tier = fallback.clone(),
            _ => {}
        }
        for (k, v) in &fm.raw {
            cm.raw.entry(k.clone()).or_insert(v.clone());
        }
    }
    if let Some(reasoning) = &cm.reasoning {
        current.capabilities.reasoning = reasoning.supported;
    }
    if current.model_guide_prompt.is_none() {
        current.model_guide_prompt = fallback.model_guide_prompt.clone();
    }
    if let Some(state) = &fallback.capabilities.provider_state {
        let current = current.capabilities.provider_state.get_or_insert_default();
        for (key, value) in state {
            current.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    current
}

pub fn limit_valid(limit: u64) -> bool {
    (1..=MAX_MODEL_TOKENS).contains(&limit)
}

pub fn limits_valid(capabilities: &CatalogCapabilities) -> bool {
    [capabilities.context_window, capabilities.max_output_tokens]
        .into_iter()
        .flatten()
        .all(limit_valid)
}

pub(crate) fn declared_limit_values(input: &Map<String, Value>) -> (Vec<&Value>, Vec<&Value>) {
    fn values<'a>(
        input: &'a Map<String, Value>,
        keys: &[&str],
        limit: &str,
        capability: &str,
        fallback: Option<&'a Value>,
    ) -> Vec<&'a Value> {
        keys.iter()
            .filter_map(|key| input.get(*key))
            .chain(input.get("limit").and_then(|value| value.get(limit)))
            .chain(
                input
                    .get("capabilities")
                    .and_then(|value| value.get(capability)),
            )
            .chain(fallback)
            .collect()
    }
    (
        values(
            input,
            &[
                "contextWindow",
                "context_window",
                "inputTokenLimit",
                "context_length",
                "max_model_len",
                "max_context_length",
            ],
            "context",
            "contextWindow",
            input.get("max_input_tokens"),
        ),
        values(
            input,
            &["maxOutputTokens", "max_output_tokens", "outputTokenLimit"],
            "output",
            "maxOutputTokens",
            input
                .get("top_provider")
                .and_then(|provider| provider.get("max_completion_tokens")),
        ),
    )
}

pub(crate) fn declared_limits(input: &Map<String, Value>) -> (Option<u64>, Option<u64>) {
    let (context, output) = declared_limit_values(input);
    (
        context.into_iter().find_map(|value| positive(Some(value))),
        output.into_iter().find_map(|value| positive(Some(value))),
    )
}

pub fn declared_modalities(input: &Map<String, Value>) -> Option<Vec<String>> {
    [
        input.get("modalities"),
        input
            .get("capabilities")
            .and_then(|capabilities| capabilities.get("modalities")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_array)
    .map(|declared| strings(declared))
    .find(|modalities| !modalities.is_empty())
}

pub fn declared_vision(input: &Map<String, Value>) -> Option<bool> {
    input.get("vision").and_then(Value::as_bool).or_else(|| {
        input
            .get("capabilities")
            .and_then(|capabilities| capabilities.get("vision"))
            .and_then(Value::as_bool)
    })
}

pub fn effective_modalities(
    declared: Option<Vec<String>>,
    bundled: &[String],
    vision: Option<bool>,
) -> Vec<String> {
    if let Some(declared) = declared {
        return declared;
    }
    if vision == Some(false) {
        return vec!["text".into()];
    }
    if !bundled.is_empty() {
        return bundled.to_vec();
    }
    if vision == Some(true) {
        vec!["text".into(), "image".into()]
    } else {
        vec!["text".into()]
    }
}

fn resolve_stored_modalities(entry: &mut ModelEntry, bundled: &[String]) {
    if entry.capabilities.modalities.is_empty() {
        entry.capabilities.modalities =
            effective_modalities(None, bundled, Some(entry.capabilities.vision));
    }
}

pub fn infer_capability_edits(base: &ModelEntry, pinned: &mut ModelEntry) {
    if pinned.normalized_override {
        return;
    }
    let marks: Vec<String> = pinned
        .metadata
        .as_ref()
        .map(|metadata| metadata.capability_override_fields.clone())
        .unwrap_or_default();
    let marked = |field: &str| marks.iter().any(|name| name == field);
    let reasoning_shape = |entry: &ModelEntry| {
        (
            entry.capabilities.reasoning,
            entry
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.reasoning.as_ref())
                .map(|reasoning| (reasoning.supported, reasoning.effort_options.clone())),
        )
    };
    fn raw<'a>(entry: &'a ModelEntry, key: &str) -> Option<&'a Value> {
        entry
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.raw.get(key))
    }
    let mut inferred = Vec::new();
    if !marked("vision") && pinned.capabilities.vision != base.capabilities.vision {
        inferred.push("vision");
    }
    if !marked("toolCalling") && pinned.capabilities.tool_calling != base.capabilities.tool_calling
    {
        inferred.push("toolCalling");
    }
    if !marked("reasoning") && reasoning_shape(pinned) != reasoning_shape(base) {
        inferred.push("reasoning");
    }
    if !marked("modalityCapabilities")
        && ["imageGeneration", "modalityCapabilities"]
            .iter()
            .any(|key| raw(pinned, key) != raw(base, key))
    {
        inferred.push("modalityCapabilities");
    }
    for field in inferred {
        declare(pinned, field);
    }
}

pub fn rebase_override(base: &ModelEntry, pinned: &ModelEntry) -> ModelEntry {
    let mut merged = base.clone();
    merged.display_name = pinned.display_name.clone();
    let marks: Vec<String> = pinned
        .metadata
        .as_ref()
        .map(|metadata| metadata.capability_override_fields.clone())
        .unwrap_or_default();
    let marked = |field: &str| marks.iter().any(|name| name == field);
    if marked("contextWindow") {
        merged.capabilities.context_window = pinned.capabilities.context_window;
    }
    if marked("maxOutputTokens") {
        merged.capabilities.max_output_tokens = pinned.capabilities.max_output_tokens;
    }
    if marked("inputLimits") {
        merged.capabilities.input_limits = pinned.capabilities.input_limits;
    }
    if marked("toolCalling") {
        merged.capabilities.tool_calling = pinned.capabilities.tool_calling;
    }
    if marked("vision") {
        merged.capabilities.vision = pinned.capabilities.vision;
    }
    if marked("reasoning") {
        merged.capabilities.reasoning = pinned.capabilities.reasoning;
    }
    if !marks.is_empty() {
        merged.metadata.get_or_insert_default();
    }
    if let Some(metadata) = merged.metadata.as_mut() {
        if marked("reasoning") {
            metadata.reasoning = pinned
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.reasoning.clone());
        }
        if marked("modalityCapabilities")
            && let Some(pinned_metadata) = pinned.metadata.as_ref()
        {
            for key in ["imageGeneration", "modalityCapabilities"] {
                match pinned_metadata.raw.get(key) {
                    Some(value) => {
                        metadata.raw.insert(key.into(), value.clone());
                    }
                    None => {
                        metadata.raw.remove(key);
                    }
                }
            }
        }
        for field in marks {
            if !metadata.capability_override_fields.contains(&field) {
                metadata.capability_override_fields.push(field);
            }
        }
    }
    merged
}

pub fn declarations_hold(entry: &ModelEntry) -> bool {
    let marked = entry
        .metadata
        .as_ref()
        .map(|metadata| metadata.capability_override_fields.as_slice())
        .unwrap_or_default();
    (entry.capabilities.context_window.is_some()
        || !marked.iter().any(|name| name == "contextWindow"))
        && (entry.capabilities.max_output_tokens.is_some()
            || !marked.iter().any(|name| name == "maxOutputTokens"))
}

pub fn declare(entry: &mut ModelEntry, field: &str) {
    let fields = &mut entry
        .metadata
        .get_or_insert_default()
        .capability_override_fields;
    if !fields.iter().any(|name| name == field) {
        fields.push(field.into());
    }
}

const ASSUMED_CONTEXT_WINDOW_TOKENS: u64 = 128_000;
const ASSUMED_MAX_OUTPUT_TOKENS: u64 = 16_384;

pub fn declare_supplied_limits(entry: &mut ModelEntry) -> bool {
    let metadata = entry.metadata.as_ref();
    let marked = metadata
        .map(|metadata| metadata.capability_override_fields.clone())
        .unwrap_or_default();
    let (declared_context, declared_output) = metadata
        .map(|metadata| declared_limits(&metadata.raw))
        .unwrap_or((None, None));
    let context = supplied_limit(
        entry.capabilities.context_window,
        marked.iter().any(|name| name == "contextWindow"),
        declared_context.is_some(),
        ASSUMED_CONTEXT_WINDOW_TOKENS,
    );
    let output = supplied_limit(
        entry.capabilities.max_output_tokens,
        marked.iter().any(|name| name == "maxOutputTokens"),
        declared_output.is_some(),
        ASSUMED_MAX_OUTPUT_TOKENS,
    );
    let mut changed = false;
    match context {
        None => {}
        Some(SuppliedLimit::Remove) => {
            entry.capabilities.context_window = None;
            changed = true;
        }
        Some(SuppliedLimit::Mark) => {
            declare(entry, "contextWindow");
            changed = true;
        }
    }
    match output {
        None => {}
        Some(SuppliedLimit::Remove) => {
            entry.capabilities.max_output_tokens = None;
            changed = true;
        }
        Some(SuppliedLimit::Mark) => {
            declare(entry, "maxOutputTokens");
            changed = true;
        }
    }
    changed
}

enum SuppliedLimit {
    Mark,
    Remove,
}

fn supplied_limit(
    value: Option<u64>,
    marked: bool,
    declared: bool,
    assumed: u64,
) -> Option<SuppliedLimit> {
    match value {
        None => None,
        Some(_) if marked => None,
        Some(_) if declared => Some(SuppliedLimit::Mark),
        Some(value) if value == assumed => Some(SuppliedLimit::Remove),
        Some(_) => Some(SuppliedLimit::Mark),
    }
}

pub fn drop_undeclared_limits(model: &mut ModelEntry) -> bool {
    let marked = model
        .metadata
        .as_ref()
        .map(|metadata| metadata.capability_override_fields.as_slice())
        .unwrap_or_default();
    let (declared_context, declared_output) = model
        .metadata
        .as_ref()
        .map(|metadata| declared_limits(&metadata.raw))
        .unwrap_or((None, None));
    let mut changed = false;
    if model.capabilities.context_window.is_some()
        && !marked.iter().any(|field| field == "contextWindow")
        && declared_context.is_none()
    {
        model.capabilities.context_window = None;
        changed = true;
    }
    if model.capabilities.max_output_tokens.is_some()
        && !marked.iter().any(|field| field == "maxOutputTokens")
        && declared_output.is_none()
    {
        model.capabilities.max_output_tokens = None;
        changed = true;
    }
    changed
}

fn inherit_reasoning(current: &mut ModelReasoning, fallback: &ModelReasoning) {
    if !current.supported {
        return;
    }
    macro_rules! inherit {
        ($($field:ident),*) => { $(
            if current.$field.is_none() { current.$field = fallback.$field.clone(); }
        )* };
    }
    inherit!(
        default_enabled,
        mode,
        effort,
        effort_options,
        level,
        level_options,
        verbosity,
        verbosity_options,
        interleaved,
        summaries,
        visibility,
        continuation,
        budget,
        notes,
        off
    );
}

fn declared_efforts(input: &Map<String, Value>) -> Option<Vec<String>> {
    let stated = |key: &str| {
        input
            .get(key)
            .or_else(|| input.get("raw").and_then(|raw| raw.get(key)))
            .and_then(Value::as_array)
    };
    if let Some(values) = stated("reasoning_options")
        .and_then(|options| {
            options
                .iter()
                .find(|option| option.get("type").and_then(Value::as_str) == Some("effort"))
        })
        .and_then(|effort| effort.get("values"))
        .and_then(Value::as_array)
    {
        return Some(effort_values(values.iter()));
    }
    if let Some(levels) = stated("supported_reasoning_levels") {
        return Some(effort_values(
            levels.iter().filter_map(|level| level.get("effort")),
        ));
    }
    stated("reasoning_levels").map(|levels| effort_values(levels.iter()))
}

fn effort_values<'a>(values: impl Iterator<Item = &'a Value>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && seen.insert(*value))
        .map(str::to_owned)
        .collect()
}

fn project_reasoning(
    value: Option<&Value>,
    options: Option<Vec<String>>,
) -> Result<Option<ModelReasoning>, ProjectionError> {
    Ok(match value {
        Some(Value::Bool(v)) => Some(ModelReasoning {
            supported: *v,
            effort_options: if *v { options } else { None },
            ..Default::default()
        }),
        Some(Value::Object(m)) => {
            let supported = m.get("supported").and_then(Value::as_bool).unwrap_or(true);
            let mut details = m.clone();
            details.remove("supported");
            details.remove("interleavedField");
            if let Some(default) = details.remove("default") {
                details.entry("defaultEnabled").or_insert(default);
            }
            if let Some(options) = details.remove("effort_options") {
                details.entry("effortOptions").or_insert(options);
            }
            if !details.contains_key("effortOptions")
                && supported
                && let Some(v) = options
            {
                details.insert(
                    "effortOptions".into(),
                    Value::Array(v.into_iter().map(Value::String).collect()),
                );
            }
            details.insert("supported".into(), Value::Bool(supported));
            Some(serde_json::from_value(Value::Object(details))?)
        }
        None => options.map(|v| ModelReasoning {
            supported: true,
            effort_options: Some(v),
            ..Default::default()
        }),
        _ => None,
    })
}
fn service_tier(value: Option<&Value>, raw: &Map<String, Value>) -> Option<ModelServiceTier> {
    if value == Some(&Value::Bool(false)) {
        return Some(ModelServiceTier::unavailable());
    }
    let extra = raw.get("extra_capabilities");
    let direct = raw.get("serviceTier").or_else(|| raw.get("service_tier"));
    let extra = extra.and_then(|v| v.get("serviceTier").or_else(|| v.get("service_tier")));
    let fast = raw
        .get("experimental")
        .and_then(|v| v.pointer("/modes/fast/provider/body"))
        .and_then(|v| string(v.get("service_tier").or_else(|| v.get("serviceTier"))))
        .map(str::trim)
        .filter(|tier| !tier.is_empty());
    let mut supported = None;
    let mut default = None;
    let mut options = vec![];
    for v in [direct, extra, value].into_iter().flatten() {
        let text = v.as_str().map(str::trim).filter(|text| !text.is_empty());
        let preference = v
            .is_object()
            .then(|| string(v.get("default").or_else(|| v.get("default_tier"))))
            .flatten()
            .map(str::trim)
            .filter(|tier| !tier.is_empty())
            .or(text);
        let support = v
            .as_bool()
            .or_else(|| v.get("supported").and_then(Value::as_bool));
        if support.is_some() && (supported.is_none() || Some(v) == value) {
            supported = support;
        }
        if preference.is_some() && (default.is_none() || Some(v) == value) {
            default = preference.map(str::to_owned);
        }
        if let Some(values) = v.get("options").and_then(Value::as_array) {
            options.extend(
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|option| !option.is_empty())
                    .map(str::to_owned),
            );
        } else if let Some(text) = text {
            options.push(text.to_owned());
        }
    }
    if let Some(fast) = fast {
        options.extend(["default".to_owned(), fast.to_owned()]);
    }
    let mut seen = HashSet::new();
    options.retain(|option| seen.insert(option.clone()));
    let supported =
        supported.or_else(|| (default.is_some() || !options.is_empty()).then_some(true))?;
    Some(ModelServiceTier {
        supported,
        default,
        options,
    })
}
fn pricing(raw: &Map<String, Value>) -> Option<ModelPricing> {
    let c = raw.get("pricing")?.as_object()?;
    Some(ModelPricing {
        input_token_price: c.get("input").and_then(Value::as_f64).filter(|n| *n >= 0.),
        output_token_price: c.get("output").and_then(Value::as_f64).filter(|n| *n >= 0.),
        currency: None,
    })
}
fn apply_capabilities(c: &mut CatalogCapabilities, m: &Map<String, Value>) {
    macro_rules! b {
        ($j:literal,$f:ident) => {
            if let Some(v) = m.get($j).and_then(Value::as_bool) {
                c.$f = v
            }
        };
    }
    b!("toolCalling", tool_calling);
    b!("streaming", streaming);
    b!("structuredOutput", structured_output);
    b!("vision", vision);
    b!("audio", audio);
    b!("reasoning", reasoning);
    if let Some(state) = m.get("providerState").and_then(Value::as_object) {
        c.provider_state
            .get_or_insert_default()
            .extend(state.clone());
    }
}

pub fn kind_of(value: &str) -> Option<String> {
    let kind = value.trim().to_lowercase().replace('_', "-");
    (!kind.is_empty() && kind != "model").then_some(kind)
}

pub fn raw_kind(raw: &Map<String, Value>) -> Option<String> {
    kind_of(string(raw.get("type"))?)
}

pub(crate) fn model_kind(metadata: &ModelMetadata) -> Option<String> {
    raw_kind(&metadata.raw)
}

pub(crate) fn entry_kind(entry: &ModelEntry) -> Option<String> {
    entry.metadata.as_ref().and_then(model_kind)
}

fn string(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
fn positive(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64).filter(|x| *x > 0)
}
fn strings(v: &[Value]) -> Vec<String> {
    v.iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_owned)
        .collect()
}
