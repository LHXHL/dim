//! The execution switches the host applies at process start. The storage is a
//! Settings source owned by the App Server, which serves it as
//! `executionSettings`; this module holds the value and the Rust port, and has
//! no settings or file dependency.
use crate::host::HostFuture;
use rutis::host::BoxFuture;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const SOURCE: &str = "execution";

pub mod prompt;

/// The switches the host applies at process start: the `execution` settings
/// document, and the `read` reply of `executionSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Switches {
    pub sandbox: bool,
    pub network: bool,
}

/// What `executionSettings` fails with: `{code, message}`.
#[derive(Debug, serde::Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ExecutionSettingsError {
    #[error("{message}")]
    Failed { message: String },
}

/// The Rust port of the `executionSettings` owner, for consumers outside the
/// App Server: the owner serves the same read on the wire. The caller's
/// cancellation is the call's own token, and a read changes nothing.
pub trait ExecutionSettingsRead: Send + Sync + 'static {
    fn read(&self, cancel: CancellationToken) -> HostFuture<'_, Switches>;
}

/// The read an assembly with no stored source serves: the switches it was
/// built with, such as an evaluation or the architecture graph (ADR 011 D1).
pub fn fixed(switches: Switches) -> Arc<dyn ExecutionSettingsRead> {
    struct Fixed(Switches);
    impl ExecutionSettingsRead for Fixed {
        fn read(&self, _: CancellationToken) -> HostFuture<'_, Switches> {
            let switches = self.0;
            Box::pin(async move { Ok(switches) })
        }
    }
    Arc::new(Fixed(switches))
}

/// A read an assembly supplies as a closure: `fixed` covers the constant
/// case, and this covers a fixture that must fail or wait.
pub fn from_read<F>(read: F) -> Arc<dyn ExecutionSettingsRead>
where
    F: Fn(
            CancellationToken,
        ) -> BoxFuture<'static, std::result::Result<Switches, crate::host::HostError>>
        + Send
        + Sync
        + 'static,
{
    struct Read<F>(F);
    impl<F> ExecutionSettingsRead for Read<F>
    where
        F: Fn(
                CancellationToken,
            )
                -> BoxFuture<'static, std::result::Result<Switches, crate::host::HostError>>
            + Send
            + Sync
            + 'static,
    {
        fn read(&self, cancel: CancellationToken) -> HostFuture<'_, Switches> {
            (self.0)(cancel)
        }
    }
    Arc::new(Read(read))
}
