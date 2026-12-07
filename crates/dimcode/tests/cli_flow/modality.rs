//! `dimcode modality` and `set-default`: the capability snapshot and one
//! default write over the public wire (Modality A.5).
use super::*;

fn hello(wire: &mut Wire) {
    wire.hello(&["modality.capabilities", "modality.configure"]);
}

fn operation(category: &str, operation: &str, available: bool) -> Value {
    let reasons = if available {
        json!([])
    } else {
        json!([{"dimension": "adapter", "detail": "No image adapter in this build"}])
    };
    json!({
        "operation": operation,
        "key": format!("modality.{category}.{operation}"),
        "available": available,
        "reasons": reasons,
        "default": null,
        "effective": {"providerId": "openai", "modelId": "gpt-image-2", "source": "automatic"},
        "options": [{"providerId": "openai", "modelId": "gpt-image-2", "available": true}],
    })
}

fn snapshot(revision: &str) -> Value {
    json!({
        "revision": revision,
        "categories": [
            {
                "category": "image",
                "available": false,
                "reasons": [{"dimension": "adapter", "detail": "No image adapter in this build"}],
                "operations": [operation("image", "generate", false), operation("image", "understand", true)],
            },
            {
                "category": "ocr",
                "available": false,
                "reasons": [{"dimension": "build", "detail": "No OCR helper in this build"}],
                "operations": [json!({
                    "operation": "recognize",
                    "key": "modality.ocr",
                    "available": false,
                    "reasons": [{"dimension": "build", "detail": "No OCR helper in this build"}],
                    "default": null,
                    "effective": null,
                    "options": [],
                })],
            },
        ],
    })
}

#[test]
fn modality_listing_renders_the_operation_table() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("modality.capabilities");
        assert_eq!(request["params"], json!({}));
        wire.reply(&request, snapshot("revision-1"));
    });
    let output = home.command().args(["modality"]).output().unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "CATEGORY\tOPERATION\tAVAILABLE\tDEFAULT\tEFFECTIVE\tREASON\n\
         image\tgenerate\tno\t-\topenai/gpt-image-2 (automatic)\tadapter: No image adapter in this build\n\
         image\tunderstand\tyes\t-\topenai/gpt-image-2 (automatic)\t-\n\
         ocr\trecognize\tno\t-\t-\tbuild: No OCR helper in this build\n"
    );
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

#[test]
fn modality_json_prints_the_reply_unchanged() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("modality.capabilities");
        wire.reply(&request, snapshot("revision-1"));
    });
    let output = home
        .command()
        .args(["modality", "--json"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed, snapshot("revision-1"));
}

#[test]
fn set_default_writes_the_revision_it_read_and_retries_a_conflict() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let read = wire.read("modality.capabilities");
        wire.reply(&read, snapshot("revision-1"));
        let write = wire.read("modality.configure");
        assert_eq!(
            write["params"],
            json!({
                "expectedRevision": "revision-1",
                "category": "image",
                "operation": "generate",
                "model": {"providerId": "openai", "modelId": "gpt-image-2"},
            })
        );
        wire.send(json!({"jsonrpc":"2.0","id":write["id"],"error":{
            "code":-32000,
            "message":"Modality defaults changed; read the current snapshot before saving again",
            "data":{"appError":"modality_conflict"}}}));
        let reread = wire.read("modality.capabilities");
        wire.reply(&reread, snapshot("revision-2"));
        let retry = wire.read("modality.configure");
        assert_eq!(retry["params"]["expectedRevision"], "revision-2");
        wire.reply(&retry, snapshot("revision-3"));
    });
    let output = home
        .command()
        .args([
            "modality",
            "set-default",
            "image.generate",
            "openai/gpt-image-2",
        ])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Set image.generate to openai/gpt-image-2.\n\
         image\tgenerate\tno\t-\topenai/gpt-image-2 (automatic)\tadapter: No image adapter in this build\n"
    );
}

#[test]
fn set_default_clear_sends_a_null_model() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let read = wire.read("modality.capabilities");
        wire.reply(&read, snapshot("revision-1"));
        let write = wire.read("modality.configure");
        assert_eq!(
            write["params"],
            json!({
                "expectedRevision": "revision-1",
                "category": "ocr",
                "model": null,
            })
        );
        wire.reply(&write, snapshot("revision-2"));
    });
    let output = home
        .command()
        .args(["modality", "set-default", "ocr", "--clear"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .starts_with("Cleared ocr.\nocr\trecognize\t"),
    );
}

#[test]
fn a_daemon_without_modality_says_so_and_exits_one() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[]);
        assert!(
            wire.trailing_request().is_none(),
            "a command for a daemon without Modality calls nothing"
        );
    });
    let output = home.command().args(["modality"]).output().unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "Error: This daemon serves no Modality.\n"
    );
}

/// The record a daemon answers with (A.4), in `state`.
fn record(task_id: &str, state: &str) -> Value {
    json!({
        "version": 1,
        "task_id": task_id,
        "client_task_id": null,
        "revision": 1,
        "category": "ocr",
        "operation": "recognize",
        "executor": {
            "kind": "host",
            "node": null,
            "target": {"providerId": "local", "modelId": "apple-vision"},
        },
        "params": {"outputMode": "text"},
        "state": state,
        "remote_handle": null,
        "progress": null,
        "result": null,
        "error": null,
        "remote_cancel": null,
        "created_at": "2026-11-07T00:00:00Z",
        "updated_at": "2026-11-07T00:00:00Z",
        "finished_at": null,
    })
}

/// `dimcode modality task status` prints a host task's row, its files and
/// the executor's target.
#[test]
fn task_status_prints_a_host_task() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["modality.capabilities", "modality.task.status"]);
        let status = wire.read("modality.task.status");
        assert_eq!(status["params"], json!({"task_id": "ocr-1"}));
        let mut answered = record("ocr-1", "succeeded");
        answered["progress"] = json!({"fraction": 1.0, "message": "Done"});
        answered["result"] = json!({"files": [
            {"name": "text.txt", "media_type": "text/plain", "bytes": 12, "sha256": "00"},
            {"name": "result.json", "media_type": "application/json", "bytes": 34, "sha256": "01"},
        ], "data": {"pages": [{"page": 1}]}});
        wire.reply(&status, json!({"task": answered}));
    });
    let output = home
        .command()
        .args(["modality", "task", "status", "ocr-1"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "ID\tSTATE\tOPERATION\tMODEL\tCREATED\n\
         ocr-1\tsucceeded\tocr.recognize\tlocal/apple-vision\t2026-11-07T00:00:00Z\n\
         Progress: 100% Done\n\
         Result: text.txt\ttext/plain\t12\n\
         Result: result.json\tapplication/json\t34\n"
    );
}

/// `dimcode modality task cancel` reports the state the owner returned.
#[test]
fn task_cancel_cancels_a_host_task() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["modality.capabilities", "modality.task.cancel"]);
        let cancel = wire.read("modality.task.cancel");
        assert_eq!(cancel["params"], json!({"task_id": "ocr-1"}));
        wire.reply(&cancel, json!({"task": record("ocr-1", "cancelled")}));
    });
    let output = home
        .command()
        .args(["modality", "task", "cancel", "ocr-1"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Cancelled ocr-1.\n"
    );
}

/// The first Ctrl+C during a wait prints the id, says the task continues,
/// and exits 130 (A.5, A8).
#[test]
fn the_first_interrupt_prints_the_id_and_exits_130() {
    use std::sync::mpsc;
    let home = Home::new();
    let (waiting, waiting_rx) = mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(&["modality.capabilities", "modality.task.submit"]);
        let submit = wire.read("modality.task.submit");
        wire.reply(&submit, json!({"task": record("ocr-2", "queued")}));
        let wait = wire.read("modality.task.wait");
        assert_eq!(wait["params"]["task_id"], "ocr-2");
        waiting.send(()).unwrap();
        // Left unanswered: the interrupt arrives while the CLI waits.
        assert!(wire.trailing_request().is_none());
    });
    let child = home
        .command()
        .args(["image", "generate", "a cat"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    waiting_rx.recv_timeout(HANG_GUARD).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let output = child.wait_with_output().unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(130));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "ocr-2\n");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Stopped waiting"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// One operation of a `modality.capabilities` reply.
fn listed<'a>(snapshot: &'a Value, category: &str, name: &str) -> &'a Value {
    snapshot["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["category"] == category)
        .and_then(|entry| {
            entry["operations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|operation| operation["operation"] == name)
        })
        .unwrap()
}

/// The product daemon's own refusal reaches the CLI unchanged: the listing's
/// reasons for `image.generate`, in order, then no task (D3, Appendix C).
#[test]
fn the_product_refusal_reaches_the_cli_unchanged() {
    let home = Home::new();
    // The first command starts the product daemon for this home.
    let listing = home
        .command()
        .args(["modality", "--json"])
        .output()
        .unwrap();
    assert!(
        listing.status.success(),
        "{}",
        String::from_utf8_lossy(&listing.stderr)
    );
    let snapshot: Value = serde_json::from_slice(&listing.stdout).unwrap();
    let generate = listed(&snapshot, "image", "generate");
    assert_eq!(generate["available"], false, "{generate}");
    let reasons = generate["reasons"].as_array().unwrap();
    assert!(!reasons.is_empty(), "{generate}");
    let mut expected = String::from("Error: image.generate is unavailable.");
    for reason in reasons {
        expected.push_str(&format!(
            "\n{}: {}",
            reason["dimension"].as_str().unwrap(),
            reason["detail"].as_str().unwrap()
        ));
    }
    expected.push('\n');

    let output = home
        .command()
        .args(["image", "generate", "a cat"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    assert_eq!(String::from_utf8_lossy(&output.stderr), expected);

    let list = home
        .command()
        .args(["modality", "task", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&list.stdout),
        "ID\tSTATE\tOPERATION\tMODEL\tCREATED\n",
        "a refused submission writes no task"
    );
}

/// A result transfer is stopped by the first Ctrl+C: no target and no
/// temporary remain, the id is printed, and the command exits 130.
#[test]
fn the_first_interrupt_stops_a_result_transfer() {
    use std::sync::mpsc;
    let home = Home::new();
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("modality-transfer-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&out).unwrap();
    let (waiting, waiting_rx) = mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(&["modality.capabilities", "modality.task.submit"]);
        let submit = wire.read("modality.task.submit");
        wire.reply(&submit, json!({"task": record("ocr-3", "queued")}));
        let wait = wire.read("modality.task.wait");
        let mut done = record("ocr-3", "succeeded");
        done["result"] = json!({"files": [
            {"name": "image-1.png", "media_type": "image/png", "bytes": 4, "sha256": "00"},
        ], "data": null});
        wire.reply(&wait, json!({"task": done}));
        let result = wire.read("modality.task.result");
        assert_eq!(result["params"]["name"], "image-1.png");
        waiting.send(()).unwrap();
        // Left unanswered: the interrupt arrives inside the transfer.
        assert!(wire.trailing_request().is_none());
    });
    let child = home
        .command()
        .args(["image", "generate", "a cat", "--out", out.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    waiting_rx.recv_timeout(HANG_GUARD).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let output = child.wait_with_output().unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(130));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "ocr-3\n");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(
            "Stopped; the task keeps its results. Fetch them with: \
             dimcode modality task wait ocr-3 --out <dir>"
        ),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_dir(&out).unwrap().count(),
        0,
        "neither the target nor a temporary exists"
    );
    fs::remove_dir_all(&out).unwrap();
}

/// The real CLI submits its inputs by `node_path` whatever their size: one
/// byte over 8 MiB and 100 MiB are accepted by the owner, and one byte over
/// 100 MiB comes back as the owner's refusal unchanged (A.5).
#[test]
fn large_inputs_go_by_node_path_and_an_over_budget_one_is_refused() {
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("modality-cli-budget-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&directory).unwrap();
    for (index, size) in [8 * 1024 * 1024 + 1u64, 100 * 1024 * 1024u64]
        .into_iter()
        .enumerate()
    {
        let home = Home::new();
        let path = directory.join(format!("input-{index}.png"));
        fs::File::create(&path).unwrap().set_len(size).unwrap();
        let id = format!("task-{index}");
        let expected = id.clone();
        let daemon = home.daemon(move |wire| {
            wire.hello(&["modality.capabilities", "modality.task.submit"]);
            let submit = wire.read("modality.task.submit");
            let file = &submit["params"]["files"][0];
            assert!(
                file["data_base64"].is_null(),
                "the CLI never inlines an input"
            );
            let node_path = file["node_path"].as_str().unwrap();
            assert!(node_path.starts_with('/'), "{node_path} is not absolute");
            assert_eq!(fs::metadata(node_path).unwrap().len(), size);
            wire.reply(&submit, json!({"task": record(&id, "queued")}));
        });
        let output = home
            .command()
            .args([
                "image",
                "generate",
                "a cat",
                path.to_str().unwrap(),
                "--no-wait",
            ])
            .output()
            .unwrap();
        daemon.join().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{expected}\n")
        );
    }

    let home = Home::new();
    let over = directory.join("over.png");
    fs::File::create(&over)
        .unwrap()
        .set_len(100 * 1024 * 1024 + 1)
        .unwrap();
    let daemon = home.daemon(|wire| {
        wire.hello(&["modality.capabilities", "modality.task.submit"]);
        let submit = wire.read("modality.task.submit");
        let node_path = submit["params"]["files"][0]["node_path"].as_str().unwrap();
        assert_eq!(
            fs::metadata(node_path).unwrap().len(),
            100 * 1024 * 1024 + 1
        );
        wire.send(json!({"jsonrpc":"2.0","id":submit["id"],"error":{
            "code":-32602,
            "message":"Files are at most 104857600 bytes per submission",
            "data":{"appError":"invalid_input"}}}));
    });
    let output = home
        .command()
        .args([
            "image",
            "generate",
            "a cat",
            over.to_str().unwrap(),
            "--no-wait",
        ])
        .output()
        .unwrap();
    daemon.join().unwrap();
    fs::remove_dir_all(&directory).unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Files are at most 104857600 bytes per submission"),
        "{stderr}"
    );
}
