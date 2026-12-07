//! Provider-produced output that reaches a client but is not local tool work.
//!
//! These are data types only: the provider bridge produces them from a model
//! stream, the Timeline stores the replay record, and the App Server projects
//! the two event projections. They carry no execution or approval meaning.

use crate::JsonObject;
use serde::{Deserialize, Serialize};

/// One provider-executed tool call and the result the provider reported for
/// it. The sink never runs it and never asks for approval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderToolOutput {
    pub call_id: String,
    pub name: String,
    pub input: JsonObject,
    pub output: JsonObject,
    pub is_error: bool,
}

/// One source a model reply cites, with the provider's placement metadata
/// preserved as it arrived (for example Unicode code-point offsets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceReference {
    pub id: String,
    pub url: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::optional_non_null"
    )]
    pub title: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::optional_non_null"
    )]
    pub provider_metadata: Option<JsonObject>,
}

/// The provider's complete assistant output for one reply, kept so a later
/// reply on the same endpoint and model can hand it back unchanged. The
/// provider owns the shape of `items`; Dim stores them in order and caps the
/// whole record at 4 MiB of compact UTF-8 JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderResponseOutput {
    pub model_id: String,
    pub endpoint: String,
    pub items: Vec<JsonObject>,
}

impl ProviderResponseOutput {
    /// Whether a request on the official DeepSeek Responses route for
    /// `model_id` hands this record back unchanged. The record is opaque
    /// provider data bound to the route that produced it: a request on any
    /// other route or for another model omits it and uses the message's plain
    /// content, so it neither sends nor pays for the record.
    pub fn replays_on(&self, official_route: bool, model_id: &str) -> bool {
        official_route
            && self.endpoint == crate::DEEPSEEK_RESPONSES_ENDPOINT
            && self.model_id == model_id
    }
}
