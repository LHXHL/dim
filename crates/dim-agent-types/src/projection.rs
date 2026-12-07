//! Outward App Server projections that carry structured MCP identity.
//!
//! Persisted Timeline events keep their own types. These views replace them
//! only where the App Server answers a `v3+` client, and `mcp` is derived at
//! that boundary.

use crate::{JsonObject, ToolMetadata};
use serde::{Deserialize, Serialize};

/// The hello feature a connection declares before any projection carries
/// structured MCP identities.
pub const MCP_IDENTITY_FEATURE: &str = "session.mcp.identity";

/// The hello feature that negotiates the per-turn provider web-search switch:
/// the daemon advertises it in `HelloResult.features`, and a connection that
/// names it in `Hello.features` receives `web_search` on `input/message`.
pub const WEB_SEARCH_FEATURE: &str = "session.submit.webSearch";

/// The entry and server-side tool name a published MCP tool was minted from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpToolIdentity {
    pub server_id: String,
    pub tool_name: String,
}

/// An approval's outward call: the persisted `ApprovalCallData` fields plus the
/// optional identity the App Server resolves for an opted-in reader.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalCallView {
    pub name: String,
    pub input: JsonObject,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::optional_non_null"
    )]
    pub mcp: Option<McpToolIdentity>,
}

impl McpToolIdentity {
    /// The identity a declaration records, when both metadata fields are
    /// present and non-empty.
    pub fn new(server_id: impl Into<String>, tool_name: impl Into<String>) -> Option<Self> {
        let (server_id, tool_name) = (server_id.into(), tool_name.into());
        (!server_id.is_empty() && !tool_name.is_empty()).then_some(Self {
            server_id,
            tool_name,
        })
    }

    /// The identity of a tool declaration's metadata, under the same rule.
    pub fn from_metadata(metadata: Option<&ToolMetadata>) -> Option<Self> {
        let metadata = metadata?;
        Self::new(
            metadata.mcp_server_id.as_deref()?,
            metadata.mcp_original_tool_name.as_deref()?,
        )
    }
}

/// A complete tool call in an outward tool-event projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallView {
    pub id: String,
    pub name: String,
    pub input: JsonObject,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::optional_non_null"
    )]
    pub mcp: Option<McpToolIdentity>,
}

impl From<&crate::ToolCall> for ToolCallView {
    fn from(call: &crate::ToolCall) -> Self {
        Self {
            id: call.id.clone(),
            name: call.name.clone(),
            input: call.input.clone(),
            mcp: None,
        }
    }
}

/// `step/tool-use-start`'s data in an outward projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolUseStartView {
    pub turn_id: String,
    pub request_id: String,
    pub call_id: String,
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::optional_non_null"
    )]
    pub mcp: Option<McpToolIdentity>,
}

/// `step/tool-use`'s data in an outward projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolUseView {
    pub turn_id: String,
    pub request_id: String,
    pub call: ToolCallView,
}

/// `step/tool-call`'s data in an outward projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallBatchView {
    pub turn_id: String,
    pub request_id: String,
    pub calls: Vec<ToolCallView>,
}
