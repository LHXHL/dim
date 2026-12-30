use super::*;
use tokio::sync::mpsc;

fn admitted(
    closed: &CancellationToken,
    close: &CloseRecorder,
) -> (Sender, Frame, mpsc::UnboundedReceiver<Frame>) {
    let (sender, outbound) = Sender::new(closed.clone(), close.clone());
    let frame = sender
        .hold(Outbound::message(
            "probe".to_owned(),
            serde_json::Map::new(),
        ))
        .expect("an admitted frame");
    (sender, frame, outbound)
}

#[test]
fn unmarked_environment_entries_keep_the_legacy_fingerprint_text() {
    let legacy: Create = serde_json::from_value(serde_json::json!({
        "cwd": "/work",
        "envs": [{"target": "box", "cwd": "/work"}]
    }))
    .expect("create params parse");
    let legacy_fingerprint = create_launch_fingerprint(&legacy, 4).expect("fingerprint serializes");
    assert!(
        !legacy_fingerprint.contains("onDemand"),
        "an unmarked request must keep the pre-upgrade fingerprint: {legacy_fingerprint}"
    );

    let marked: Create = serde_json::from_value(serde_json::json!({
        "cwd": "/work",
        "envs": [{"target": "box", "cwd": "/work", "onDemand": true}]
    }))
    .expect("create params parse");
    let marked_fingerprint = create_launch_fingerprint(&marked, 4).expect("fingerprint serializes");
    assert!(
        marked_fingerprint.contains("\"onDemand\":true"),
        "a marked request must take part in the fingerprint: {marked_fingerprint}"
    );
}

#[test]
fn default_environment_context_and_input_guide_keep_legacy_launch_fingerprint() {
    let omitted: Create = serde_json::from_value(serde_json::json!({
        "cwd": "/work"
    }))
    .expect("create params parse");
    let explicit_auto: Create = serde_json::from_value(serde_json::json!({
        "cwd": "/work",
        "environmentContext": "auto",
        "inputGuide": "auto"
    }))
    .expect("create params parse");
    let omitted_fp = create_launch_fingerprint(&omitted, 4).expect("fingerprint serializes");
    let auto_fp = create_launch_fingerprint(&explicit_auto, 4).expect("fingerprint serializes");
    assert_eq!(omitted_fp, auto_fp);
    assert!(
        !omitted_fp.contains("environment_context") && !omitted_fp.contains("input_guide"),
        "default values must not alter the launch fingerprint: {omitted_fp}"
    );

    let env_off: Create = serde_json::from_value(serde_json::json!({
        "cwd": "/work",
        "environmentContext": "off"
    }))
    .expect("create params parse");
    let guide_off: Create = serde_json::from_value(serde_json::json!({
        "cwd": "/work",
        "inputGuide": "off"
    }))
    .expect("create params parse");
    let env_off_fp = create_launch_fingerprint(&env_off, 4).expect("fingerprint serializes");
    let guide_off_fp = create_launch_fingerprint(&guide_off, 4).expect("fingerprint serializes");
    assert_ne!(omitted_fp, env_off_fp);
    assert_ne!(omitted_fp, guide_off_fp);
    assert_ne!(env_off_fp, guide_off_fp);
}

#[tokio::test]
async fn a_writer_failure_records_the_error_kind_once() {
    let closed = CancellationToken::new();
    let close = CloseRecorder::default();
    let (sender, frame, outbound) = admitted(&closed, &close);
    sender.push(frame);
    let writer = Connection::write_loop(
        closed.clone(),
        Duration::from_secs(1),
        close.clone(),
        outbound,
        Writer::Failing(io::ErrorKind::BrokenPipe),
    )
    .await;
    assert!(writer.is_none());
    assert!(closed.is_cancelled());
    assert_eq!(
        close.take(),
        Some(CloseReason::WriteError {
            kind: io::ErrorKind::BrokenPipe,
        })
    );
}

#[tokio::test]
async fn a_stalled_writer_records_the_timeout_once() {
    let closed = CancellationToken::new();
    let close = CloseRecorder::default();
    let (sender, frame, outbound) = admitted(&closed, &close);
    sender.push(frame);
    let writer = Connection::write_loop(
        closed.clone(),
        Duration::from_millis(10),
        close.clone(),
        outbound,
        Writer::Stalled,
    )
    .await;
    assert!(writer.is_none());
    assert!(closed.is_cancelled());
    assert_eq!(close.take(), Some(CloseReason::WriteTimeout));
}
