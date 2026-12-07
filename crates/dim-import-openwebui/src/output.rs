//! OpenWebUI's structured replay items, in the order they appear in the export.

use crate::MessageError;
use base64::{Engine, engine::general_purpose::STANDARD};
use dim_agent_types::{
    ImageSource, ImageSourceType, JsonObject, MessagePart, ToolContent, ToolContentBlock,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Output {
    Message {
        role: Option<String>,
        content: Vec<TextChunk>,
    },
    Reasoning {
        #[serde(default)]
        content: Vec<TextChunk>,
        #[serde(default)]
        summary: Vec<TextChunk>,
        encrypted_content: Option<String>,
        reasoning_details: Option<Value>,
    },
    FunctionCall {
        call_id: String,
        #[serde(flatten)]
        execution: Function,
        provider_function: Option<Function>,
        provider_batch: Option<serde::de::IgnoredAny>,
        status: String,
    },
    #[serde(rename = "function_call_output")]
    ToolResult {
        call_id: String,
        output: Vec<ResultChunk>,
        status: Option<String>,
        #[serde(default)]
        files: Vec<Value>,
        #[serde(default)]
        embeds: Vec<Value>,
    },
    #[serde(rename = "open_webui:code_interpreter")]
    CodeInterpreter {
        code: String,
        output: Option<Value>,
        status: Option<String>,
    },
}

#[derive(Deserialize)]
pub(super) struct Function {
    name: String,
    #[serde(flatten)]
    arguments: Arguments,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Arguments {
    Original {
        #[serde(rename = "original_arguments")]
        arguments: Value,
    },
    Execution {
        arguments: Value,
    },
}

impl Arguments {
    fn into_object(self, call: &str) -> Result<JsonObject, MessageError> {
        let (Self::Original { arguments } | Self::Execution { arguments }) = self;
        match arguments {
            Value::Object(object) => Ok(object),
            Value::String(encoded) => serde_json::from_str(&encoded)
                .map_err(|_| MessageError::InvalidArguments(call.to_owned())),
            _ => Err(MessageError::InvalidArguments(call.to_owned())),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum TextChunk {
    OutputText { text: String },
    SummaryText { text: String },
}

impl TextChunk {
    fn text(self) -> String {
        match self {
            Self::OutputText { text } | Self::SummaryText { text } => text,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum ResultChunk {
    InputText { text: String },
    InputImage { image_url: String },
}

impl Output {
    pub(super) fn into_part(
        self,
        failed_calls: &mut HashSet<String>,
    ) -> Result<MessagePart, MessageError> {
        match self {
            Self::Message { role, content } => {
                if let Some(role) = role
                    && role != "assistant"
                {
                    return Err(MessageError::UnsupportedRole(role));
                }
                Ok(text_part(
                    content.into_iter().map(TextChunk::text).collect(),
                ))
            }
            Self::Reasoning {
                content,
                summary,
                encrypted_content,
                reasoning_details,
            } => {
                if encrypted_content.is_some() || reasoning_details.is_some() {
                    return Err(MessageError::ProviderReasoning);
                }
                let chunks = if summary.is_empty() { content } else { summary };
                Ok(MessagePart::Thinking {
                    provider_metadata: None,
                    thinking: chunks.into_iter().map(TextChunk::text).collect(),
                    start_time: None,
                    end_time: None,
                })
            }
            Self::FunctionCall {
                call_id,
                execution,
                provider_function,
                provider_batch,
                status,
            } => {
                if provider_batch.is_some() {
                    return Err(MessageError::ProviderBatch(call_id));
                }
                let Function { name, arguments } = provider_function.unwrap_or(execution);
                if call_id.is_empty() || name.is_empty() {
                    return Err(MessageError::MissingCallIdentity);
                }
                if failed(&call_id, &status)? {
                    failed_calls.insert(call_id.clone());
                }
                let input = arguments.into_object(&call_id)?;
                Ok(MessagePart::ToolUse {
                    provider_metadata: None,
                    id: call_id,
                    name,
                    input,
                    start_time: None,
                })
            }
            Self::ToolResult {
                call_id,
                output,
                status,
                files,
                embeds,
            } => {
                if call_id.is_empty() {
                    return Err(MessageError::MissingCallIdentity);
                }
                if !files.is_empty() || !embeds.is_empty() {
                    return Err(MessageError::Attachments);
                }
                let call_failed = failed_calls.remove(&call_id);
                let result_failed = status.as_deref().map(|s| failed(&call_id, s)).transpose()?;
                if call_failed && result_failed == Some(false) {
                    return Err(MessageError::ContradictoryStatus(call_id));
                }
                let is_error = result_failed.unwrap_or(call_failed);
                Ok(MessagePart::ToolResult {
                    tool_use_id: call_id,
                    content: tool_content(output)?,
                    structured_content: None,
                    is_error: Some(is_error),
                })
            }
            Self::CodeInterpreter {
                code,
                output,
                status,
            } => {
                if let Some(status) = status
                    && status != "completed"
                {
                    return Err(MessageError::InterpreterStatus(status));
                }
                let output = match output {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(text)) => text,
                    Some(Value::Object(fields)) => {
                        let mut text = String::new();
                        for (key, value) in fields {
                            let Some(value) = value.as_str() else {
                                return Err(MessageError::InterpreterOutput);
                            };
                            if !matches!(key.as_str(), "stdout" | "result")
                                || (!text.is_empty() && !value.is_empty())
                            {
                                return Err(MessageError::InterpreterOutput);
                            }
                            text.push_str(value);
                        }
                        text
                    }
                    _ => return Err(MessageError::InterpreterOutput),
                };
                let mut parts = Vec::new();
                if !code.is_empty() {
                    parts.push(format!("<code_interpreter>\n{code}\n</code_interpreter>"));
                }
                if !output.is_empty() {
                    parts.push(format!(
                        "<code_interpreter_output>\n{output}\n</code_interpreter_output>"
                    ));
                }
                Ok(text_part(parts.join("\n")))
            }
        }
    }
}

fn failed(call: &str, status: &str) -> Result<bool, MessageError> {
    match status {
        "completed" => Ok(false),
        "failed" | "rejected" => Ok(true),
        _ => Err(MessageError::UnsettledStatus {
            call: call.into(),
            status: status.into(),
        }),
    }
}

pub(super) fn text_part(text: String) -> MessagePart {
    MessagePart::Text {
        provider_metadata: None,
        text,
        start_time: None,
        end_time: None,
    }
}

fn tool_content(output: Vec<ResultChunk>) -> Result<ToolContent, MessageError> {
    let mut blocks = Vec::with_capacity(output.len());
    let count = output.len();
    for chunk in output {
        blocks.push(match chunk {
            ResultChunk::InputText { text } if count == 1 => return Ok(ToolContent::Text(text)),
            ResultChunk::InputText { text } => ToolContentBlock::Text { text },
            ResultChunk::InputImage { image_url } => ToolContentBlock::Image {
                source: image_source(&image_url)?,
            },
        });
    }
    Ok(ToolContent::Blocks(blocks))
}

fn image_source(url: &str) -> Result<ImageSource, MessageError> {
    let (header, data) = url.split_once(',').ok_or(MessageError::ImageReference)?;
    let media_type = header
        .strip_prefix("data:")
        .and_then(|s| s.strip_suffix(";base64"))
        .filter(|s| {
            s.strip_prefix("image/")
                .is_some_and(|subtype| !subtype.is_empty() && !subtype.contains(';'))
        })
        .ok_or(MessageError::ImageReference)?;
    if data.is_empty() || STANDARD.decode(data).is_err() {
        return Err(MessageError::ImageData);
    }
    Ok(ImageSource {
        file_id: None,
        source_type: ImageSourceType::Base64,
        media_type: media_type.to_owned(),
        data: Some(data.to_owned()),
        url: None,
    })
}
