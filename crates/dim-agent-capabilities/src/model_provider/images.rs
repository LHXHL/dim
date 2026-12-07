//! Image blocks in a request the model cannot take become content references
//! per request (Attachments A.1). The rule covers user content and tool
//! results alike. A vision-capable model receives a sendable image as it is
//! when the destination takes its format. The adopted input and the history
//! are never changed.
use crate::host::{HostError, SessionFiles};
use crate::images::{ImageDestination, RequestImageBudget};
use crate::images::{
    REQUEST_IMAGE_FORMATS, image_reference, image_reference_or_placeholder, takes_image_format,
};
use base64::Engine;
use dim_agent_types::*;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const NO_IMAGE_INPUT: &str = "[Image omitted: the current model does not accept images.]";

/// What one image becomes in the request copy.
enum Routed {
    /// The source is already the form this model takes.
    Keep,
    /// The file-backed source resolved to the bytes this model takes.
    Resolved(ImageSource),
    /// The reference or placeholder that replaces the image.
    Text(String),
}

/// Fits the newest user input first, followed by newer history, within the destination's limits.
pub(super) async fn adapt(
    request: &Arc<ModelRequest>,
    files: Option<&SessionFiles>,
    destination: ImageDestination<'_>,
    cancel: &CancellationToken,
) -> Result<Arc<ModelRequest>, HostError> {
    let mut budget = RequestImageBudget::new(
        request
            .capability_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.capabilities.input_limits),
    );
    let route = ImageRoute {
        request,
        files,
        destination,
        cancel,
    };
    route.messages(Some(&mut budget)).await
}

/// Reduces only materialized historical pixels after a transport rejects the whole payload.
pub(super) async fn without_history_pixels(
    request: &Arc<ModelRequest>,
    cancel: &CancellationToken,
) -> Result<Arc<ModelRequest>, HostError> {
    ImageRoute {
        request,
        files: None,
        destination: ImageDestination::default(),
        cancel,
    }
    .messages(None)
    .await
}

struct ImageRoute<'a> {
    request: &'a Arc<ModelRequest>,
    files: Option<&'a SessionFiles>,
    destination: ImageDestination<'a>,
    cancel: &'a CancellationToken,
}

impl ImageRoute<'_> {
    async fn messages(
        &self,
        mut budget: Option<&mut RequestImageBudget>,
    ) -> Result<Arc<ModelRequest>, HostError> {
        let messages = &self.request.messages;
        let latest = self.request.operator_message().filter(|&index| {
            messages
                .get(index)
                .is_some_and(|message| message.role == Role::User)
        });
        let order = latest.filter(|_| budget.is_some()).into_iter().chain(
            (0..messages.len())
                .rev()
                .filter(|index| Some(*index) != latest),
        );
        let mut changed = None;
        for index in order {
            if let Some(message) = self
                .replace_images(
                    &messages[index],
                    budget.as_deref_mut(),
                    Some(index) == latest,
                )
                .await?
            {
                changed.get_or_insert_with(|| messages.clone())[index] = Arc::new(message);
            }
        }
        Ok(match changed {
            Some(messages) => Arc::new(ModelRequest {
                messages,
                ..(**self.request).clone()
            }),
            None => self.request.clone(),
        })
    }

    async fn replace_images(
        &self,
        message: &Message,
        mut budget: Option<&mut RequestImageBudget>,
        required: bool,
    ) -> Result<Option<Message>, HostError> {
        let MessageContent::Parts(parts) = &message.content else {
            return Ok(None);
        };
        let mut replacements = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            let replacement = match part {
                MessagePart::Image { source } => {
                    match self.route(source, budget.as_deref_mut(), required).await? {
                        Routed::Keep => None,
                        Routed::Resolved(source) => Some(MessagePart::Image { source }),
                        Routed::Text(text) => Some(MessagePart::Text {
                            provider_metadata: None,
                            text,
                            start_time: None,
                            end_time: None,
                        }),
                    }
                }
                MessagePart::ToolResult {
                    tool_use_id,
                    content: ToolContent::Blocks(blocks),
                    structured_content,
                    is_error,
                } => {
                    let mut replacements = Vec::new();
                    for (index, block) in blocks.iter().enumerate() {
                        let ToolContentBlock::Image { source } = block else {
                            continue;
                        };
                        match self.route(source, budget.as_deref_mut(), required).await? {
                            Routed::Keep => {}
                            Routed::Resolved(source) => {
                                replacements.push((index, ToolContentBlock::Image { source }));
                            }
                            Routed::Text(text) => {
                                replacements.push((index, ToolContentBlock::Text { text }));
                            }
                        }
                    }
                    (!replacements.is_empty()).then(|| MessagePart::ToolResult {
                        tool_use_id: tool_use_id.clone(),
                        content: ToolContent::Blocks(replace_selected(blocks, replacements)),
                        structured_content: structured_content.clone(),
                        is_error: *is_error,
                    })
                }
                _ => None,
            };
            if let Some(part) = replacement {
                replacements.push((index, part));
            }
        }
        Ok((!replacements.is_empty()).then(|| Message {
            role: message.role,
            content: MessageContent::Parts(replace_selected(parts, replacements)),
            response_output: message.response_output.clone(),
        }))
    }

    /// The form one image takes for this model: sent as it is when the model
    /// takes images, the image is sendable and the destination takes its format;
    /// else its reference or placeholder. A file-backed source is validated after
    /// it is resolved too: an empty owned file is not an image even though it has
    /// an id and a supported format.
    async fn route(
        &self,
        source: &ImageSource,
        budget: Option<&mut RequestImageBudget>,
        required: bool,
    ) -> Result<Routed, HostError> {
        crate::context_policy::check_cancel(self.cancel)?;
        let Some(budget) = budget else {
            return Ok(if source.source_type == ImageSourceType::Base64 {
                Routed::Text(image_reference_or_placeholder(source))
            } else {
                Routed::Keep
            });
        };
        let vision = self
            .request
            .capability_snapshot
            .as_ref()
            .is_none_or(|snapshot| snapshot.capabilities.vision);
        let resolved = if source.source_type == ImageSourceType::File && sendable(source) {
            Some(
                crate::session_files::resolve(self.request, self.files, source, self.cancel)
                    .await?,
            )
        } else {
            None
        };
        let source = resolved.as_ref().unwrap_or(source);
        if vision
            && sendable(source)
            && takes_image_format(
                self.destination.protocol,
                self.destination.preset,
                &source.media_type,
            )
        {
            match budget.include(source.data.as_ref().map_or(0, String::len)) {
                Ok(()) => return Ok(resolved.map_or(Routed::Keep, Routed::Resolved)),
                Err(error) if required => return Err(error),
                Err(_) => {}
            }
        }
        Ok(Routed::Text(if vision {
            image_reference_or_placeholder(source)
        } else {
            image_reference(source).unwrap_or_else(|| NO_IMAGE_INPUT.into())
        }))
    }
}

fn replace_selected<T: Clone>(values: &[T], replacements: Vec<(usize, T)>) -> Vec<T> {
    let mut replacements = replacements.into_iter().peekable();
    values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            if replacements.peek().is_some_and(|(at, _)| *at == index) {
                replacements.next().unwrap().1
            } else {
                value.clone()
            }
        })
        .collect()
}

/// A URL source, a file without an id, undecodable data or a format adapters
/// do not accept (A10).
fn sendable(source: &ImageSource) -> bool {
    REQUEST_IMAGE_FORMATS.contains(&source.media_type.as_str())
        && match source.source_type {
            ImageSourceType::File => source.file_id.as_ref().is_some_and(|id| !id.is_empty()),
            ImageSourceType::Base64 => source.data.as_deref().is_some_and(|data| {
                !data.is_empty()
                    && base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .is_ok()
            }),
            ImageSourceType::Url => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{SessionFileError, SessionFilesService, StoredSessionFile};
    use std::path::PathBuf;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Files {
        opened: AtomicUsize,
    }

    impl SessionFilesService for Files {
        fn read(
            &self,
            _: String,
            _: String,
            offset: u64,
            _: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, SessionFileError>> + Send + '_>> {
            if offset == 0 {
                self.opened.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async move {
                Ok(if offset == 0 {
                    vec![b'x'; 100]
                } else {
                    Vec::new()
                })
            })
        }

        fn put(
            &self,
            _: String,
            _: String,
            _: Vec<u8>,
            _: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<StoredSessionFile, SessionFileError>> + Send + '_>>
        {
            unimplemented!("the test only reads files")
        }

        fn register(
            &self,
            _: String,
            _: PathBuf,
        ) -> Pin<Box<dyn Future<Output = Result<(), SessionFileError>> + Send + '_>> {
            unimplemented!("the test only reads files")
        }

        fn owns(
            &self,
            _: String,
            _: PathBuf,
        ) -> Pin<Box<dyn Future<Output = Result<bool, SessionFileError>> + Send + '_>> {
            unimplemented!("the test only reads files")
        }

        fn owned_paths(
            &self,
            _: String,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<PathBuf>, SessionFileError>> + Send + '_>>
        {
            unimplemented!("the test only reads files")
        }
    }

    fn file_image(id: &str) -> ImageSource {
        ImageSource {
            source_type: ImageSourceType::File,
            media_type: "image/png".into(),
            data: None,
            url: None,
            file_id: Some(id.into()),
        }
    }

    #[tokio::test]
    async fn the_encoded_image_budget_stops_adaptation_before_the_remaining_images() {
        let opened = Arc::new(Files {
            opened: AtomicUsize::new(0),
        });
        let files = SessionFiles(opened.clone());
        let mut request = ModelRequest::new(
            "provider",
            "model",
            vec![Message {
                role: Role::User,
                content: MessageContent::Parts(vec![
                    MessagePart::Image {
                        source: file_image("first"),
                    },
                    MessagePart::Image {
                        source: file_image("second"),
                    },
                ]),
                response_output: None,
            }],
        );
        request.capability_snapshot = Some(ModelCapabilitySnapshot {
            target: ModelId {
                provider_id: request.provider_id.clone(),
                model_id: request.model_id.clone(),
            },
            capabilities: ModelCapabilities {
                vision: true,
                input_limits: Some(ModelInputLimits {
                    max_request_bytes: std::num::NonZeroU32::new(128),
                    ..Default::default()
                }),
                ..ModelCapabilities::with_limits(32_000, 4096)
            },
            reasoning: None,
            service_tier: None,
        });
        request.metadata = Some(RequestMetadata {
            session_id: Some("owner".into()),
            turn_input: Some(TurnInput::Operator(0)),
            ..Default::default()
        });
        let error = adapt(
            &Arc::new(request),
            Some(&files),
            ImageDestination::default(),
            &CancellationToken::new(),
        )
        .await
        .expect_err("the first image exceeds the encoded-image budget");
        assert!(
            error.to_string().contains("Model request images exceed"),
            "the failure names the budget: {error}"
        );
        assert_eq!(
            opened.opened.load(Ordering::SeqCst),
            1,
            "adaptation stops before the remaining image is read"
        );
    }
}
