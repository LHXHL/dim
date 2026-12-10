use std::{
    fmt, io,
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputChannel {
    Reliable,
    Held,
}
impl OutputChannel {
    fn label(self) -> &'static str {
        match self {
            Self::Reliable => "reliable",
            Self::Held => "held",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CloseReason {
    OutputFull {
        channel: OutputChannel,
        queued_frames: usize,
        queued_bytes: usize,
    },
    FrameTooLarge {
        channel: OutputChannel,
        limit_bytes: usize,
    },
    WriteTimeout,
    WriteError {
        kind: io::ErrorKind,
    },
    ReadEof,
    ReadError {
        kind: io::ErrorKind,
    },
    HelloTimeout,
    UnsupportedProtocol {
        requested: u32,
    },
    ServerStopping,
    UploadComplete,
    ServerInstanceChanged,
    HubShutdown,
    AttentionClosed,
    Cancelled,
}
impl fmt::Display for CloseReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutputFull {
                channel,
                queued_frames,
                queued_bytes,
            } => write!(
                formatter,
                "output_full output={} queued_frames={queued_frames} queued_bytes={queued_bytes}",
                channel.label()
            ),
            Self::FrameTooLarge {
                channel,
                limit_bytes,
            } => write!(
                formatter,
                "frame_too_large output={} limit_bytes={limit_bytes}",
                channel.label()
            ),
            Self::WriteTimeout => formatter.write_str("write_timeout"),
            Self::WriteError { kind } => write!(formatter, "write_error kind={kind:?}"),
            Self::ReadEof => formatter.write_str("read_eof"),
            Self::ReadError { kind } => write!(formatter, "read_error kind={kind:?}"),
            Self::HelloTimeout => formatter.write_str("hello_timeout"),
            Self::UnsupportedProtocol { requested } => {
                write!(formatter, "unsupported_protocol requested={requested}")
            }
            Self::ServerStopping => formatter.write_str("server_stopping"),
            Self::UploadComplete => formatter.write_str("upload_complete"),
            Self::ServerInstanceChanged => formatter.write_str("server_instance_changed"),
            Self::HubShutdown => formatter.write_str("hub_shutdown"),
            Self::AttentionClosed => formatter.write_str("attention_closed"),
            Self::Cancelled => formatter.write_str("cancelled"),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct CloseRecorder(Arc<Mutex<Option<CloseReason>>>);
impl CloseRecorder {
    pub(crate) fn record(&self, reason: CloseReason) {
        let mut recorded = self.0.lock().expect("close reason");
        if recorded.is_none() {
            *recorded = Some(reason);
        }
    }
    pub(crate) fn take(&self) -> Option<CloseReason> {
        self.0.lock().expect("close reason").take()
    }
}
