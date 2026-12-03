//! Shared helpers for one model call outside a conversation: the caller's
//! target, the image rule a route applies, and the collection every owner's
//! `providerService.invoke` runs.
use crate::host::{HostError, HostErrorKind, ModelChunk, ModelStopReason, ModelStream};
use crate::images::takes_image_format;
use dim_agent_types::Usage;
use dim_agent_types::{
    ContentBlock, ImageSource, MessageContent, MessagePart, ModelCapabilitySnapshot, ModelConfig,
    ModelId, ModelProtocol, ModelRequest, ToolContent,
};
use futures_util::StreamExt;
use std::time::Instant;

/// What the model's owner resolves before the shared run.
pub struct AuxiliaryTarget {
    /// The model the caller named; the owner never substitutes another.
    pub model: ModelId,
    /// The configuration the owner would send for a Session request, with the
    /// model's adopted output allowance in `max_tokens`.
    pub config: ModelConfig,
    pub capability_snapshot: Option<ModelCapabilitySnapshot>,
}

/// The text a stream produced, its stop and usage.
pub struct Collected {
    pub text: String,
    pub stop_reason: ModelStopReason,
    pub usage: Option<Usage>,
}

/// Reads one attempt's stream to its stop. Thinking output is dropped.
pub async fn collect(mut stream: ModelStream) -> Result<Collected, HostError> {
    let (mut text, mut usage, mut stop_reason) = (String::new(), None, None);
    while let Some(chunk) = stream.next().await {
        match chunk? {
            ModelChunk::Text(delta) => text.push_str(&delta),
            ModelChunk::Usage(value) => usage = Some(value),
            ModelChunk::MessageStop { reason, .. } => stop_reason = Some(reason),
            _ => {}
        }
    }
    let stop_reason =
        stop_reason.ok_or_else(|| HostError::failed("Model stream ended without a stop"))?;
    if stop_reason == ModelStopReason::ToolUse {
        return Err(HostError::failed(
            "Model stopped for a tool it was not offered",
        ));
    }
    Ok(Collected {
        text,
        stop_reason,
        usage,
    })
}

/// A standalone call has no conversation a content reference could resolve
/// against, so an image the destination does not take as pixels fails the
/// call instead of becoming a reference the model cannot read.
pub fn explicit_images<'a>(request: &'a ModelRequest) -> Result<Vec<&'a ImageSource>, HostError> {
    let mut images = Vec::new();
    let mut budget = crate::images::RequestImageBudget::new(
        request
            .capability_snapshot
            .as_ref()
            .and_then(|s| s.capabilities.input_limits),
    );
    let mut include = |source: &'a ImageSource| -> Result<(), HostError> {
        budget
            .include(source.data.as_ref().map_or(0, String::len))
            .map_err(|error| {
                HostError::classified(HostErrorKind::InvalidRequest, error.to_string())
            })?;
        images.push(source);
        Ok(())
    };
    for message in &request.messages {
        let MessageContent::Parts(parts) = &message.content else {
            continue;
        };
        for part in parts {
            match part {
                MessagePart::Image { source } => include(source)?,
                MessagePart::ToolResult {
                    content: ToolContent::Blocks(blocks),
                    ..
                } => {
                    for block in blocks {
                        if let ContentBlock::Image { source } = block {
                            include(source)?;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(images)
}

/// Fails when the destination does not take the image's format as pixels.
pub fn require_sendable_image(
    protocol: Option<ModelProtocol>,
    preset: Option<&str>,
    media_type: &str,
) -> Result<(), HostError> {
    if takes_image_format(protocol, preset, media_type) {
        return Ok(());
    }
    Err(HostError::classified(
        HostErrorKind::InvalidRequest,
        format!("The image model does not accept {media_type}"),
    ))
}

/// Records one finished invocation under `provider.invoke`: provider, model,
/// outcome, duration and token usage, never request or reply content.
pub fn record(model: &ModelId, started: Instant, result: Result<&Collected, &HostError>) {
    let outcome = match result {
        Ok(_) => "completed",
        Err(HostError::Cancelled(_)) => "cancelled",
        Err(_) => "failed",
    };
    let usage = result.ok().and_then(|reply| reply.usage.as_ref());
    tracing::info!(
        target: "provider.invoke",
        provider_id = %model.provider_id,
        model_id = %model.model_id,
        outcome,
        duration_ms = started.elapsed().as_millis() as u64,
        prompt_tokens = usage.map(|usage| usage.prompt_tokens),
        completion_tokens = usage.map(|usage| usage.completion_tokens),
    );
}
