use dim_agent_capabilities::environment::MountTarget;
use dim_agent_capabilities::host_platform::{TaskFailure, WaitReply, WaitStatus};
use dim_agent_capabilities::workspace_tools::background::remote_stop_report_for_test;
use rutis_bridge::session::{Error, HostDispatch, Reply, Value};
use serde_json::{Value as JsonValue, json};
use std::sync::Arc;

struct StopDispatch {
    reply: WaitReply,
}

impl HostDispatch for StopDispatch {
    fn methods(&self) -> Option<JsonValue> {
        Some(json!({"wait": "async", "kill": "async", "settle": "async"}))
    }

    fn invoke(&self, method: &str, _args: Value) -> Reply {
        match method {
            "wait" => Ok(Value::from(serde_json::to_value(&self.reply).unwrap())),
            "kill" | "settle" => Ok(Value::from(JsonValue::Null)),
            other => Err(Error::value(format!("unexpected method {other}"))),
        }
    }
}

async fn remote_stop(status: WaitStatus, failure: Option<TaskFailure>) -> &'static str {
    remote_stop_report_for_test(
        MountTarget::remote("stop-remote").unwrap(),
        Arc::new(StopDispatch {
            reply: WaitReply {
                status,
                text: None,
                exit_code: None,
                signal: None,
                duration_ms: 0,
                output_path: None,
                output_bytes: 0,
                output_truncated: false,
                preview: String::new(),
                preview_truncated: false,
                failure,
                failure_note: None,
            },
        }),
        "remote",
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_stop_counts_only_a_cancelled_terminal_as_stopped() {
    assert_eq!(remote_stop(WaitStatus::Cancelled, None).await, "stopped");
    assert_eq!(remote_stop(WaitStatus::Exited, None).await, "ended");
    assert_eq!(remote_stop(WaitStatus::Running, None).await, "unconfirmed");
    assert_eq!(
        remote_stop(WaitStatus::Failed, Some(TaskFailure::OwnerUnloaded)).await,
        "unconfirmed"
    );
    assert_eq!(
        remote_stop(WaitStatus::Failed, Some(TaskFailure::CommandFailed)).await,
        "ended"
    );
}

#[tokio::test]
async fn owner_unload_cannot_confirm_stop() {
    assert_eq!(
        remote_stop(WaitStatus::Cancelled, Some(TaskFailure::OwnerUnloaded)).await,
        "unconfirmed"
    );
}
