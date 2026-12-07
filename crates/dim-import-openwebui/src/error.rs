use thiserror::Error;

/// Where conversion of the export stopped.
#[derive(Debug, PartialEq, Eq, Error)]
pub enum ParseError {
    #[error("invalid OpenWebUI export: {0}")]
    InvalidJson(String),
    #[error("chat {0} names no active message")]
    NoActiveMessage(String),
    #[error("chat {chat} names an active message {message} it does not contain")]
    UnknownActiveMessage { chat: String, message: String },
    #[error("chat {chat}, message {message}: {reason}")]
    InvalidMessage {
        chat: String,
        message: String,
        #[source]
        reason: MessageError,
    },
}

/// The active message or output item that cannot be represented in a transcript.
#[derive(Debug, PartialEq, Eq, Error)]
pub enum MessageError {
    #[error("invalid message or output item: {0}")]
    InvalidFormat(String),
    #[error("message id disagrees with its history key")]
    IdMismatch,
    #[error("missing parent {0}")]
    BrokenChain(String),
    #[error("cycle in parentId chain")]
    Cycle,
    #[error("unsupported role {0}")]
    UnsupportedRole(String),
    #[error("missing source timestamp")]
    MissingTimestamp,
    #[error("timestamp exceeds millisecond range")]
    TimestampOverflow,
    #[error("unsupported attachments or embeds")]
    Attachments,
    #[error("unsupported non-text or missing message content")]
    NonTextContent,
    #[error("unsupported structured output on a user message")]
    UserOutput,
    #[error("unsupported provider-specific reasoning metadata")]
    ProviderReasoning,
    #[error("empty tool call id or name")]
    MissingCallIdentity,
    #[error("tool call {0} arguments must encode a JSON object")]
    InvalidArguments(String),
    #[error("tool call {call} has unfinished or unknown status {status}")]
    UnsettledStatus { call: String, status: String },
    #[error("tool call {0} failed or was rejected, but its result says completed")]
    ContradictoryStatus(String),
    #[error(
        "tool call {0} belongs to a provider_batch whose combined result cannot be replayed by this reader"
    )]
    ProviderBatch(String),
    #[error("unsupported code_interpreter status {0}")]
    InterpreterStatus(String),
    #[error("unsupported compound or non-text code_interpreter output")]
    InterpreterOutput,
    #[error("input_image requires a base64 image data URL with its media type")]
    ImageReference,
    #[error("invalid input_image base64 data")]
    ImageData,
}
