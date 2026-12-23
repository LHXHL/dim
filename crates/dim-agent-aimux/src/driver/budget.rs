use std::{
    collections::HashMap,
    io::Write,
    sync::{Arc, Mutex, Weak},
};

use dim_agent_capabilities::host::{HostError, HostErrorKind, ModelDecisionRequest};
use dim_agent_capabilities::images::MAX_BASE64_BYTES;
use dim_agent_types::{
    ImageSource, ImageSourceType, MessageContent, MessagePart, ModelRequest, SystemPrompt,
    SystemPromptPart, ToolContent, ToolContentBlock,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};
use tokio_util::sync::CancellationToken;

const FAST_PATH_BODY_BYTES: usize = 256 * 1024;
const PROVIDER_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const PROCESS_BUDGET_BYTES: usize = 256 * 1024 * 1024;
const BUDGET_UNIT_BYTES: usize = 64 * 1024;
pub(super) const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024 * 1024;

pub(super) struct RequestSize {
    pub(super) bytes: usize,
    pub(super) images: bool,
}

pub(super) fn estimate_request(request: &ModelRequest) -> RequestSize {
    let mut bytes = 0;
    let mut images = false;
    match request.system.as_deref() {
        Some(SystemPrompt::Text(text)) => bytes += text.len(),
        Some(SystemPrompt::Parts(parts)) => {
            for part in parts {
                let SystemPromptPart::Text { text, .. } = part;
                bytes += text.len();
            }
        }
        None => {}
    }
    for message in &request.messages {
        match &message.content {
            MessageContent::Text(text) => bytes += text.len(),
            MessageContent::Parts(parts) => {
                for part in parts {
                    match part {
                        MessagePart::Text { text, .. } => bytes += text.len(),
                        MessagePart::Image { source } => {
                            images = true;
                            bytes += image_bytes(source);
                        }
                        MessagePart::ToolUse { name, input, .. } => {
                            bytes += name.len();
                            bytes += json_bytes(input);
                        }
                        MessagePart::ToolResult {
                            content,
                            structured_content,
                            ..
                        } => {
                            match content {
                                ToolContent::Text(text) => bytes += text.len(),
                                ToolContent::Blocks(blocks) => {
                                    for block in blocks {
                                        match block {
                                            ToolContentBlock::Text { text } => {
                                                bytes += text.len();
                                            }
                                            ToolContentBlock::Image { source } => {
                                                images = true;
                                                bytes += image_bytes(source);
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(structured) = structured_content {
                                bytes += json_bytes(structured);
                            }
                        }
                        MessagePart::Thinking { thinking, .. } => bytes += thinking.len(),
                    }
                }
            }
        }
    }
    RequestSize { bytes, images }
}

pub(super) fn estimate_decision(request: &ModelDecisionRequest) -> RequestSize {
    let mut bytes = request.state.len();
    for question in &request.questions {
        bytes += question.instructions.len();
        for option in &question.options {
            bytes += option.description.len();
        }
    }
    bytes += request.images.iter().map(image_bytes).sum::<usize>();
    RequestSize {
        bytes,
        images: !request.images.is_empty(),
    }
}

fn image_bytes(source: &ImageSource) -> usize {
    match &source.data {
        Some(data) => data.len(),
        None => match source.source_type {
            ImageSourceType::Url => source.url.as_ref().map_or(0, String::len),
            ImageSourceType::Base64 | ImageSourceType::File => MAX_BASE64_BYTES as usize,
        },
    }
}

fn json_bytes<T: serde::Serialize>(value: &T) -> usize {
    struct Counter(usize);
    impl Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

pub(super) struct RequestBudget {
    fast_path_bytes: usize,
    provider_units: usize,
    process_units: usize,
    process: Arc<Semaphore>,
    providers: Mutex<HashMap<(String, String), Weak<Semaphore>>>,
}

struct CapacityWait<'a> {
    provider_id: &'a str,
    model_id: &'a str,
    cancel_message: &'static str,
    generation: &'a CancellationToken,
    cancel: &'a CancellationToken,
}

impl RequestBudget {
    pub(super) fn production() -> Self {
        Self::new(
            FAST_PATH_BODY_BYTES,
            PROVIDER_BUDGET_BYTES,
            PROCESS_BUDGET_BYTES,
        )
    }

    pub(super) fn new(fast_path_bytes: usize, provider_bytes: usize, process_bytes: usize) -> Self {
        let provider_units = provider_bytes / BUDGET_UNIT_BYTES;
        let process_units = process_bytes / BUDGET_UNIT_BYTES;
        Self {
            fast_path_bytes,
            provider_units,
            process_units,
            process: Arc::new(Semaphore::new(process_units)),
            providers: Mutex::new(HashMap::new()),
        }
    }

    pub(super) async fn acquire(
        &self,
        request: &ModelRequest,
        base_url: &str,
        cancel_message: &'static str,
        generation: &CancellationToken,
        cancel: &CancellationToken,
    ) -> Result<RequestPermit, HostError> {
        let size = estimate_request(request);
        self.take(
            size,
            (request.provider_id.clone(), base_url.to_owned()),
            &CapacityWait {
                provider_id: &request.provider_id,
                model_id: &request.model_id,
                cancel_message,
                generation,
                cancel,
            },
        )
        .await
    }

    pub(super) async fn acquire_decision(
        &self,
        request: &ModelDecisionRequest,
        base_url: &str,
        cancel_message: &'static str,
        generation: &CancellationToken,
        cancel: &CancellationToken,
    ) -> Result<RequestPermit, HostError> {
        let size = estimate_decision(request);
        self.take(
            size,
            (request.provider_id.clone(), base_url.to_owned()),
            &CapacityWait {
                provider_id: &request.provider_id,
                model_id: &request.model_id,
                cancel_message,
                generation,
                cancel,
            },
        )
        .await
    }

    async fn take(
        &self,
        size: RequestSize,
        key: (String, String),
        wait: &CapacityWait<'_>,
    ) -> Result<RequestPermit, HostError> {
        if !size.images && size.bytes < self.fast_path_bytes {
            return Ok(RequestPermit {
                _provider: None,
                _process: None,
            });
        }
        let process = self.process.clone();
        let provider = self.provider(&key);
        let units = size
            .bytes
            .min(MAX_REQUEST_BODY_BYTES)
            .min(self.process_units)
            .min(self.provider_units)
            .div_ceil(BUDGET_UNIT_BYTES) as u32;
        let provider_permit = self.wait(provider, units, &size, "provider", wait).await?;
        let process_permit = self.wait(process, units, &size, "process", wait).await?;
        Ok(RequestPermit {
            _provider: Some(provider_permit),
            _process: Some(process_permit),
        })
    }

    fn provider(&self, key: &(String, String)) -> Arc<Semaphore> {
        let mut providers = self.providers.lock().unwrap();
        if let Some(provider) = providers.get(key).and_then(Weak::upgrade) {
            return provider;
        }
        let provider = Arc::new(Semaphore::new(self.provider_units));
        providers.insert(key.clone(), Arc::downgrade(&provider));
        provider
    }

    async fn wait(
        &self,
        semaphore: Arc<Semaphore>,
        units: u32,
        size: &RequestSize,
        scope: &'static str,
        wait: &CapacityWait<'_>,
    ) -> Result<OwnedSemaphorePermit, HostError> {
        let CapacityWait {
            provider_id,
            model_id,
            cancel_message,
            generation,
            cancel,
        } = wait;
        match semaphore.clone().try_acquire_many_owned(units) {
            Ok(permit) => return Ok(permit),
            Err(TryAcquireError::Closed) => {
                return Err(HostError::failed("Model request capacity is closed"));
            }
            Err(TryAcquireError::NoPermits) => {}
        }
        let started = tokio::time::Instant::now();
        let outcome = tokio::select! {
            biased;
            _ = generation.cancelled() => Outcome::OwnerClosed,
            _ = cancel.cancelled() => Outcome::Cancelled,
            permit = semaphore.acquire_many_owned(units) => match permit {
                Ok(permit) => Outcome::Acquired(permit),
                Err(_) => Outcome::CapacityClosed,
            },
        };
        let waited_ms = started.elapsed().as_millis();
        match outcome {
            Outcome::Acquired(permit) => {
                tracing::warn!(
                    provider_id,
                    model_id,
                    requested_bytes = size.bytes,
                    scope,
                    waited_ms,
                    outcome = "acquired",
                    "model request waited for response capacity"
                );
                Ok(permit)
            }
            Outcome::Cancelled => {
                tracing::warn!(
                    provider_id,
                    model_id,
                    requested_bytes = size.bytes,
                    scope,
                    waited_ms,
                    outcome = "cancelled",
                    "model request waited for response capacity"
                );
                Err(HostError::Cancelled((*cancel_message).into()))
            }
            Outcome::OwnerClosed => {
                tracing::warn!(
                    provider_id,
                    model_id,
                    requested_bytes = size.bytes,
                    scope,
                    waited_ms,
                    outcome = "closed",
                    "model request waited for response capacity"
                );
                Err(HostError::classified(
                    HostErrorKind::OwnerClosed,
                    "Aimux owner is closed",
                ))
            }
            Outcome::CapacityClosed => {
                tracing::warn!(
                    provider_id,
                    model_id,
                    requested_bytes = size.bytes,
                    scope,
                    waited_ms,
                    outcome = "closed",
                    "model request waited for response capacity"
                );
                Err(HostError::failed("Model request capacity is closed"))
            }
        }
    }
}

enum Outcome {
    Acquired(OwnedSemaphorePermit),
    Cancelled,
    OwnerClosed,
    CapacityClosed,
}

pub(super) struct RequestPermit {
    _provider: Option<OwnedSemaphorePermit>,
    _process: Option<OwnedSemaphorePermit>,
}
