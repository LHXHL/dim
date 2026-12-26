mod process_activity;

#[cfg(feature = "testing")]
pub use process_activity::process_activity_with_shutdown;
pub use process_activity::{
    ProcessActivity, ProcessActivityError, ProcessFault, ProcessPublication, ShutdownError,
    ShutdownReply, ShutdownRequest, closing_token, forced, is_ready, is_shutdown_requested, open,
    request_shutdown, settle_shutdown, settled, shutdown_requested, take_fault, try_pause,
};

#[derive(Debug, Clone, Copy, Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}
