use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ManagementInfo {
    pub(super) provider_id: String,
    pub(super) source: String,
    pub(super) display_name: String,
    pub(super) enabled: Option<bool>,
    pub(super) version: Option<u32>,
    pub(super) connection: Option<ManagementConnection>,
    pub(super) account: Option<ManagementAccount>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ManagementEntry {
    #[serde(flatten)]
    pub(super) info: ManagementInfo,
    pub(super) preferences: std::collections::BTreeMap<String, serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ManagementUpdateSummary {
    #[serde(flatten)]
    pub(super) info: ManagementInfo,
    pub(super) models_listed: Option<ModelsListed>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ManagementAccount {
    pub(super) namespace: String,
    pub(super) login_methods: Vec<String>,
    pub(super) state: Option<ManagementAccountState>,
}

#[derive(Deserialize)]
pub(super) struct ManagementAccountState {
    pub(super) account: Option<crate::model::session::Account>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountGeneration {
    pub(super) credential_epoch: String,
    pub(super) generation: u64,
}

#[derive(Deserialize)]
pub(super) struct AccountStatus {
    #[serde(flatten)]
    pub(super) generation: AccountGeneration,
    pub(super) account: Option<Account>,
}

pub(super) enum AccountRead {
    Providers(String),
    Status(String),
}
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ModelsListed {
    Listed,
    Bundled,
    Unsupported,
    Disabled,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ManagementConnection {
    pub(super) driver_kind: String,
    pub(super) auth: serde_json::Value,
    pub(super) base_url: String,
    pub(super) credential_configured: bool,
    #[serde(default)]
    pub(super) glued_prefix: Option<String>,
}
#[derive(Deserialize)]
pub(super) struct ProviderManagement {
    pub(super) providers: Vec<ManagementEntry>,
}
#[derive(Deserialize)]
pub(super) struct ProviderManagementPage {
    pub(super) providers: Vec<ManagementInfo>,
    pub(super) errors: Vec<ManagementError>,
    pub(super) next: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ManagementError {
    pub(super) provider_id: String,
    pub(super) message: String,
}

pub(super) enum ReconnectOutcome {
    Restored,
    Exited,
    Failed(crate::Error),
}

#[derive(Default)]
pub(super) struct CatchUp {
    pub(super) through: u64,
    pub(super) turn_completed: bool,
    pub(super) turn_interrupted: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WebToggled {
    pub(super) enabled: bool,
    pub(super) open: bool,
    #[serde(default)]
    pub(super) url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StateNotice {
    pub(super) session_id: String,
    pub(super) branch_id: String,
    pub(super) running: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ContextUsage {
    pub(super) context_window: f64,
    pub(super) output_tokens: f64,
    pub(super) threshold_tokens: f64,
    pub(super) estimated_input_tokens: f64,
    pub(super) baseline_source: String,
}

impl ContextUsage {
    pub(super) fn input(&self) -> u64 {
        tokens(self.estimated_input_tokens)
    }

    pub(super) fn window(&self) -> u64 {
        tokens(self.context_window)
    }

    pub(super) fn reading(&self) -> ContextReading {
        ContextReading {
            input: self.input(),
            window: self.window(),
            threshold: tokens(self.threshold_tokens),
        }
    }

    pub(super) fn describe(&self) -> String {
        let (input, window) = (self.input(), self.window());
        let percent = (input * 100).checked_div(window).unwrap_or(0);
        let basis = match self.baseline_source.as_str() {
            "provider_baseline" => "counted by the provider",
            _ => "estimated",
        };
        format!(
            "Context: {} / {} tokens ({percent}%), {basis} · output up to {} · compacts at {}",
            group(input),
            group(window),
            group(tokens(self.output_tokens)),
            group(tokens(self.threshold_tokens)),
        )
    }
}

pub(super) fn tokens(value: f64) -> u64 {
    value.max(0.0).round() as u64
}

pub(super) struct LineConfiguration {
    pub(super) sequence: u64,
    pub(super) configuration: Configuration,
}

#[derive(Clone, Copy)]
pub(super) struct LastUsage {
    pub(super) prompt_tokens: u64,
    pub(super) cache_read_tokens: Option<u64>,
}

impl LastUsage {
    pub(super) fn percent(&self) -> Option<String> {
        cache_hit_rate(self.prompt_tokens, self.cache_read_tokens)
    }
}

pub(super) fn cache_hit_rate(prompt_tokens: u64, cache_read_tokens: Option<u64>) -> Option<String> {
    let cache_read_tokens = cache_read_tokens?;
    if prompt_tokens == 0 || cache_read_tokens > prompt_tokens {
        return None;
    }
    if cache_read_tokens == prompt_tokens {
        return Some("100%".to_owned());
    }
    if cache_read_tokens == 0 {
        return Some("0%".to_owned());
    }
    let tenths = u128::from(cache_read_tokens) * 1000 / u128::from(prompt_tokens);
    Some(if tenths >= 990 {
        format!("{}.{}%", tenths / 10, tenths % 10)
    } else if tenths >= 10 {
        format!("{}%", tenths / 10)
    } else {
        "<1%".to_owned()
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ClosedNotice {
    pub(super) session_id: String,
}

pub(super) fn describe_session_totals(totals: &dim_agent_types::SessionUsageSummary) -> String {
    let total = tokens(totals.total.total_tokens);
    let prompt = tokens(totals.total.prompt_tokens);
    let completion = tokens(totals.total.completion_tokens);
    let conversation = tokens(totals.conversation.total_tokens);
    let compaction = tokens(totals.compaction.total_tokens);
    let approval_review = tokens(totals.approval_review.total_tokens);
    let mut line = format!(
        "Session total: {} tokens ({} in · {} out)",
        group(total),
        group(prompt),
        group(completion),
    );
    if compaction > 0 || approval_review > 0 {
        line.push_str(&format!(" · conversation {}", group(conversation)));
        if compaction > 0 {
            line.push_str(&format!(" · compaction {}", group(compaction)));
        }
        if approval_review > 0 {
            line.push_str(&format!(" · auto-review {}", group(approval_review)));
        }
    }
    line
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ApprovalNotice {
    pub(super) session_id: String,
    pub(super) branch_id: String,
    pub(super) request_id: String,
    pub(super) call: ApprovalCallView,
    pub(super) reason: String,
    #[serde(default)]
    pub(super) env: Option<String>,
    #[serde(default)]
    pub(super) grant: Option<dim_agent_types::grant::SessionGrant>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AutoReviewDocument {
    #[serde(default)]
    pub(super) model: Option<dim_agent_types::ModelId>,
    #[serde(default)]
    pub(super) decision_model: Option<dim_agent_types::ModelId>,
}

pub(super) fn parse_auto_review_document(
    value: serde_json::Value,
) -> Result<AutoReviewDocument, String> {
    serde_json::from_value(value)
        .map_err(|error| format!("Invalid auto-review settings document: {error}"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CancelNotice {
    pub(super) session_id: String,
    pub(super) request_id: String,
    pub(super) branch_id: String,
}

#[derive(Serialize)]
pub(super) struct EmptyEnvRequest {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionIdEnvRequest<'a> {
    pub(super) session_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionEnvTargetRequest<'a> {
    pub(super) session_id: &'a str,
    pub(super) target: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionEnvAttachRequest<'a> {
    pub(super) session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) target: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cwd: Option<&'a str>,
    pub(super) make_default: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) owner: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) provision: Option<&'static str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EnvManifestWire {
    pub(super) os: Option<String>,
    pub(super) arch: Option<String>,
    pub(super) home: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionEnvEntryWire {
    pub(super) target: String,
    #[serde(default)]
    pub(super) cwd: String,
    #[serde(default)]
    pub(super) online: bool,
    pub(super) manifest: Option<EnvManifestWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionEnvsWire {
    pub(super) envs: Vec<SessionEnvEntryWire>,
    pub(super) default_env: String,
}

impl From<SessionEnvsWire> for crate::model::session::SessionEnvs {
    fn from(wire: SessionEnvsWire) -> Self {
        Self {
            envs: wire
                .envs
                .into_iter()
                .map(|entry| crate::model::session::SessionEnvEntry {
                    target: entry.target,
                    cwd: entry.cwd,
                    online: entry.online,
                    os: entry.manifest.as_ref().and_then(|m| m.os.clone()),
                    arch: entry.manifest.and_then(|m| m.arch),
                })
                .collect(),
            default_env: wire.default_env,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HostEnvWire {
    pub(super) target: String,
    #[serde(default)]
    pub(super) online: bool,
    pub(super) manifest: Option<EnvManifestWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HostEnvironmentsWire {
    pub(super) environments: Vec<HostEnvWire>,
}

impl From<HostEnvWire> for crate::model::session::HostEnvironmentItem {
    fn from(wire: HostEnvWire) -> Self {
        let (os, arch, home) = match wire.manifest {
            Some(manifest) => (manifest.os, manifest.arch, manifest.home),
            None => (None, None, None),
        };
        Self {
            target: wire.target,
            online: wire.online,
            os,
            arch,
            home,
        }
    }
}

pub(super) fn parse_session_envs(
    value: &serde_json::Value,
) -> Option<crate::model::session::SessionEnvs> {
    serde_json::from_value::<SessionEnvsWire>(value.clone())
        .ok()
        .map(Into::into)
}
