use super::*;
use std::sync::mpsc;

#[test]
fn the_product_profile_installs_native_titles_without_a_foreign_runtime() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let output = home.command().args(["mcp", "list"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stream = UnixStream::connect(home.0.join("rust/daemon.sock")).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    let mut wire = Wire::new(stream);
    let mut id = 0;
    let mut call = |method: &str, params: Value| {
        id += 1;
        wire.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        loop {
            let mut line = String::new();
            assert_ne!(wire.0.read_line(&mut line).unwrap(), 0);
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == id {
                break reply;
            }
        }
    };
    let hello = call("hello", json!({"protocolVersion":4,"clientKind":"cli"}));
    assert!(hello.get("result").is_some(), "{hello}");
    let settings = call(
        "settings.read",
        json!({"source":"session-title","scope":"user"}),
    );
    assert_eq!(
        settings["result"]["document"]["enabled"], true,
        "{settings}"
    );
    let provider = "018ec73f-0000-7000-8000-000000000098";
    let configured = call(
        "provider.create",
        json!({"providerId":provider,"displayName":"Title profile fixture",
        "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"anonymous"}},
        "models":[{"modelId":"title","displayName":"Title","status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(32_000,128)}],"enabled":true}),
    );
    assert!(configured.get("result").is_some(), "{configured}");
    let selected = call(
        "provider.select",
        json!({"providerId":provider,"modelId":"title"}),
    );
    assert!(selected.get("result").is_some(), "{selected}");
    let created = call(
        "session.create",
        json!({"cwd":home.0,"interactive":true,"tools":[]}),
    );
    let session = created["result"]["sessionId"]
        .as_str()
        .expect("the product creates a Session");
    let deadline = Instant::now() + PATIENCE;
    loop {
        let renamed = call(
            "session.rename",
            json!({"sessionId":session,"title":"Native profile title"}),
        );
        if let Some(result) = renamed.get("result") {
            assert_eq!(result["title"], "Native profile title");
            assert_eq!(result["titleSource"], "manual");
            break;
        }
        assert!(
            ["service_reloading", "unknown_method"]
                .iter()
                .any(|code| renamed["error"]["data"]["appError"] == *code),
            "{renamed}"
        );
        assert!(
            Instant::now() < deadline,
            "SessionTitle activates in the product profile"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        home.command()
            .args(["daemon", "stop"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

fn renamed(request: &Value) -> Value {
    json!({
        "title": request["params"]["title"],
        "titleSource": if request["params"]["title"].is_null() { Value::Null } else { json!("manual") },
        "revision": 1
    })
}

fn startup(wire: &mut Wire, extra: &[&str]) {
    wire.hello(extra);
    let attach = wire.read("session.attach");
    wire.reply(&attach, attach_record(&attach));
    let history = wire.read("session.history");
    wire.reply(
        &history,
        json!({"events":[],"through":8,"nextAfter":8,"done":true}),
    );
    wire.no_context();
    let providers = wire.read("account.providers");
    wire.reply(&providers, json!([]));
}

fn serve_until_exit(wire: &mut Wire, forbidden: &str) -> Vec<Value> {
    let mut titles = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        match wire.0.read_line(&mut line) {
            Ok(0) => return titles,
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => return titles,
        }
        let request: Value = serde_json::from_str(&line).unwrap();
        match request["method"].as_str().unwrap_or_default() {
            "session.rename" => {
                titles.push(request["params"]["title"].clone());
                wire.reply(&request, renamed(&request));
            }
            "session.submit" => {
                let text = request["params"]["text"].as_str().unwrap_or_default();
                assert!(
                    !text.contains(forbidden),
                    "the command reached the model as {text:?}"
                );
                wire.reply(&request, json!({"event":{}}));
            }
            "session.context.usage" => {
                wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method: session.context.usage",
                    "data":{"appError":"unknown_method"}}}));
            }
            "session.idle" => wire.reply(&request, json!({"sequence":8})),
            "session.detach" => wire.reply(&request, json!({})),
            other => panic!("unexpected request {other} {request}"),
        }
    }
}

#[test]
fn session_rename_sets_the_manual_title() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[]);
        let rename = wire.read("session.rename");
        assert_eq!(
            rename["params"],
            json!({"sessionId":"session","title":"Manual title"})
        );
        wire.reply(&rename, renamed(&rename));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "rename", "session", "Manual title"])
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
        "Renamed to Manual title\n"
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn session_rename_clear_sends_a_null_title() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[]);
        let rename = wire.read("session.rename");
        assert_eq!(
            rename["params"],
            json!({"sessionId":"session","title":null})
        );
        wire.reply(&rename, renamed(&rename));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "rename", "session", "--clear"])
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
        "The Session is now untitled.\n"
    );
}

#[test]
fn session_rename_without_a_title_is_a_usage_error() {
    let home = Home::new();
    for args in [
        vec!["session", "rename", "session"],
        vec!["session", "rename", "session", "Manual title", "--clear"],
        vec!["session", "rename", "session", ""],
        vec!["session", "rename", "session", "  "],
    ] {
        let output = home.command().args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Use session rename SESSION TITLE or session rename SESSION --clear"),
            "{args:?}: {stderr}"
        );
        assert!(
            !home.0.join("rust/daemon.sock").exists(),
            "a usage error connects to no daemon"
        );
    }
}

#[test]
fn session_rename_calls_the_method_and_reports_unknown_method_as_unsupported() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[]);
        let rename = wire.read("session.rename");
        assert_eq!(
            rename["params"],
            json!({"sessionId":"session","title":"Manual title"})
        );
        wire.send(json!({"jsonrpc":"2.0","id":rename["id"],"error":{
            "code":-32601,"message":"Unknown method: session.rename",
            "data":{"appError":"unknown_method"}}}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "rename", "session", "Manual title"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("This daemon does not support renaming Sessions"),
        "{stderr}"
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn session_rename_reports_an_unknown_session() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[]);
        let rename = wire.read("session.rename");
        wire.send(json!({"jsonrpc":"2.0","id":rename["id"],"error":{
            "code":-32000,"message":"Session is closed",
            "data":{"appError":"session_closed"}}}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "rename", "gone", "Manual title"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Session is closed"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn tui_rename_sets_and_clears_the_title_without_submitting_it() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            startup(wire, &[]);
            let titles = serve_until_exit(wire, "/rename");
            assert_eq!(titles, vec![json!("Foo"), Value::Null]);
        });
        let mut command = home.command();
        command.arg(if fullscreen {
            "--fullscreen"
        } else {
            "--scrollback"
        });
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        terminal.write(b"/rename Foo\r");
        terminal.until("Renamed to Foo");
        terminal.write(b"/rename --clear\r");
        terminal.until("The Session is now untitled.");
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success(), "{}", terminal.transcript);
        daemon.join().unwrap();
    }
}

#[test]
fn tui_palette_rename_waits_for_the_title() {
    for fullscreen in [false, true] {
        for key in [b"\r".as_slice(), b"\t".as_slice()] {
            let home = Home::new();
            let daemon = home.daemon(move |wire| {
                startup(wire, &[]);
                let titles = serve_until_exit(wire, "/rename");
                assert_eq!(titles, vec![json!("Foo")], "Enter or Tab renamed early");
            });
            let mut command = home.command();
            command.arg(if fullscreen {
                "--fullscreen"
            } else {
                "--scrollback"
            });
            let mut terminal = Terminal::resume_tui(command);
            terminal.until("test / model");
            terminal.write(b"/ren");
            terminal.raw(key);
            terminal.write(b"Foo\r");
            terminal.until("Renamed to Foo");
            terminal.write(b"/exit\r");
            terminal.until("Bye!");
            assert!(terminal.wait().success(), "{}", terminal.transcript);
            daemon.join().unwrap();
        }
    }
}

#[test]
fn tui_rename_alone_is_refused_with_the_needs_notice() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let daemon = home.daemon(|wire| {
            startup(wire, &[]);
            let titles = serve_until_exit(wire, "/rename");
            assert!(titles.is_empty(), "{titles:?}");
        });
        let mut command = home.command();
        command.arg(if fullscreen {
            "--fullscreen"
        } else {
            "--scrollback"
        });
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        terminal.write(b"/rename");
        terminal.raw(b"\r");
        terminal.raw(b"\r");
        terminal.until("/rename needs <title>");
        terminal.raw(b"\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f");
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success(), "{}", terminal.transcript);
        daemon.join().unwrap();
    }
}

#[test]
fn tui_rename_during_a_running_turn_is_a_command_not_a_queued_input() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let (running, is_running) = mpsc::channel();
        let daemon = home.daemon(move |wire| {
            startup(wire, &[]);
            let submit = wire.read("session.submit");
            assert_eq!(submit["params"]["text"], "hello");
            wire.reply(&submit, json!({"event":{}}));
            wire.notice(
                "session.state",
                json!({"sessionId":"session","branchId":"main","running":true,"stopping":false}),
            );
            running.send(()).unwrap();
            let mut line = String::new();
            loop {
                line.clear();
                match wire.0.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["method"].as_str().unwrap_or_default() {
                    "session.rename" => {
                        assert_eq!(request["params"]["title"], "Foo");
                        wire.reply(&request, renamed(&request));
                    }
                    "session.submit" => {
                        let text = request["params"]["text"].as_str().unwrap_or_default();
                        assert!(
                            !text.contains("/rename"),
                            "the command was queued as an input: {text:?}"
                        );
                        wire.reply(&request, json!({"event":{}}));
                    }
                    "session.context.usage" => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                    "session.idle" => wire.reply(&request, json!({"sequence":8})),
                    "session.detach" => wire.reply(&request, json!({})),
                    other => panic!("unexpected request {other} {request}"),
                }
            }
        });
        let mut command = home.command();
        command.arg(if fullscreen {
            "--fullscreen"
        } else {
            "--scrollback"
        });
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        terminal.write(b"hello\r");
        is_running.recv_timeout(PATIENCE).unwrap();
        terminal.until("esc interrupt");
        terminal.write(b"/rename Foo\r");
        terminal.until("Renamed to Foo");
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success(), "{}", terminal.transcript);
        daemon.join().unwrap();
    }
}

#[test]
fn tui_rename_without_a_session_sends_nothing() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let daemon = home.daemon(|wire| {
            startup(wire, &[]);
            let titles = serve_until_exit(wire, "/rename");
            assert!(titles.is_empty(), "{titles:?}");
        });
        let mut command = home.command();
        command.arg(if fullscreen {
            "--fullscreen"
        } else {
            "--scrollback"
        });
        sized(&mut command, 120, 24);
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        terminal.write(b"/new\r");
        terminal.until("─ new session ─");
        terminal.write(b"/rename Foo\r");
        terminal.until("/rename needs a session");
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success(), "{}", terminal.transcript);
        daemon.join().unwrap();
    }
}

#[test]
fn tui_rename_reports_a_daemon_without_the_method() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let daemon = home.daemon(|wire| {
            startup(wire, &[]);
            let mut line = String::new();
            loop {
                line.clear();
                match wire.0.read_line(&mut line) {
                    Ok(0) => return,
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => return,
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["method"].as_str().unwrap_or_default() {
                    "session.rename" => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method: session.rename",
                        "data":{"appError":"unknown_method"}}})),
                    "session.submit" => {
                        let text = request["params"]["text"].as_str().unwrap_or_default();
                        assert!(!text.contains("/rename"), "{text:?}");
                        wire.reply(&request, json!({"event":{}}));
                    }
                    "session.context.usage" => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                    "session.idle" => wire.reply(&request, json!({"sequence":8})),
                    "session.detach" => wire.reply(&request, json!({})),
                    other => panic!("unexpected request {other} {request}"),
                }
            }
        });
        let mut command = home.command();
        command.arg(if fullscreen {
            "--fullscreen"
        } else {
            "--scrollback"
        });
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        terminal.write(b"/rename Foo\r");
        terminal.until("This daemon does not support renaming Sessions");
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success(), "{}", terminal.transcript);
        daemon.join().unwrap();
    }
}

#[test]
fn help_lists_the_session_commands() {
    let home = Home::new();
    for args in [vec!["--help"], vec!["session", "--help"]] {
        let output = home.command().args(&args).output().unwrap();
        assert!(output.status.success(), "{args:?}");
        let help = String::from_utf8(output.stdout).unwrap();
        for entry in [
            "session rename SESSION TITLE",
            "session delete SESSION",
            "session cleanup",
            "/rename TITLE|--clear",
        ] {
            assert!(help.contains(entry), "{args:?} lacks {entry}");
        }
    }
    assert!(!home.0.join("rust/daemon.sock").exists());
}

fn summary(id: &str, title: Option<&str>, ago: u64) -> Value {
    json!({
        "sessionId": id,
        "cwd": "/workspace",
        "model": {"providerId":"test","modelId":"model"},
        "createdAt": 1,
        "running": false,
        "sequence": 8,
        "attachedClients": 0,
        "updatedAt": now_ms().saturating_sub(ago),
        "title": title,
        "closed": false,
    })
}

fn state(mut session: Value, closed: bool, running: bool, clients: usize) -> Value {
    session["closed"] = json!(closed);
    session["running"] = json!(running);
    session["attachedClients"] = json!(clients);
    session
}

fn origin(mut session: Value, origin: &str) -> Value {
    session["origin"] = json!(origin);
    session
}

fn require_inactive(id: &str) -> Value {
    json!({"sessionId": id, "requireInactive": true})
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

const HOUR: u64 = 60 * 60 * 1000;

fn three_sessions() -> Value {
    json!([
        summary("c", Some("Newest"), HOUR),
        summary("b", Some("Middle"), 24 * HOUR + HOUR),
        summary("a", None, 3 * 24 * HOUR + HOUR),
    ])
}

#[test]
fn session_delete_reports_a_deleted_session() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.delete", "session.summaries"]);
        let delete = wire.read("session.delete");
        assert_eq!(delete["params"], json!({"sessionId":"session"}));
        wire.reply(&delete, json!({"deleted": true}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "delete", "session"])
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
        "Deleted session\n"
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn session_delete_reports_a_delete_that_removed_nothing() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.delete"]);
        let delete = wire.read("session.delete");
        assert_eq!(delete["params"], json!({"sessionId":"gone"}));
        wire.reply(&delete, json!({"deleted": false}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "delete", "gone"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Nothing was removed: no stored Session gone."),
        "{stderr}"
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn session_delete_reads_a_reply_without_the_field_as_a_delete() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.delete"]);
        let delete = wire.read("session.delete");
        wire.reply(&delete, json!({}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "delete", "session"])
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
        "Deleted session\n"
    );
}

#[test]
fn session_delete_and_cleanup_report_a_daemon_without_the_method() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries"]);
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "delete", "session"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("This daemon does not support deleting Sessions"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries"]);
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "1", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("This daemon does not support cleaning up Sessions"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn session_cleanup_never_selects_a_launched_session() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        let mut sessions = three_sessions();
        for (index, class) in ["automation", "internal", "acp"].iter().enumerate() {
            sessions.as_array_mut().unwrap().push(origin(
                summary(
                    &format!("{class}-{index}"),
                    Some("Hidden"),
                    4 * 24 * HOUR + HOUR,
                ),
                class,
            ));
        }
        wire.reply(&listed, sessions);
        let delete = wire.read("session.delete");
        assert_eq!(delete["params"], require_inactive("a"));
        wire.reply(&delete, json!({}));
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--older-than", "2d", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        ["a\t-\t3d ago", "Deleted a"],
        "only the conversation is selected and deleted, so the launched rows survive"
    );
}

#[test]
fn session_cleanup_selects_by_age_and_keeps_nothing_without_a_terminal() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(&listed, three_sessions());
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--older-than", "2d"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("pass --yes"), "{stderr}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        ["a\t-\t3d ago"],
        "the selection is the Session older than two days"
    );
}

#[test]
fn session_cleanup_by_keep_deletes_exactly_the_selection() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(&listed, three_sessions());
        for expected in ["b", "a"] {
            let delete = wire.read("session.delete");
            assert_eq!(delete["params"], require_inactive(expected));
            wire.reply(&delete, json!({}));
        }
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "1", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            "b\tMiddle\t1d ago",
            "a\t-\t3d ago",
            "Deleted b",
            "Deleted a",
        ],
        "the preview names the selection, then each delete reports"
    );
}

#[test]
fn session_cleanup_names_a_failed_id_and_prints_its_retry() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(&listed, three_sessions());
        let first = wire.read("session.delete");
        assert_eq!(first["params"], require_inactive("b"));
        wire.send(json!({"jsonrpc":"2.0","id":first["id"],"error":{
            "code":-32000,"message":"fixture storage_failed",
            "data":{"appError":"storage_failed"}}}));
        let second = wire.read("session.delete");
        assert_eq!(second["params"], require_inactive("a"));
        wire.reply(&second, json!({}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "1", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Cannot delete b: fixture storage_failed"),
        "{stderr}"
    );
    assert!(
        stderr.contains("dimcode session delete b"),
        "the failed id has a retry command: {stderr}"
    );
    assert!(!stderr.contains("dimcode session delete a"), "{stderr}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("Deleted a"),
        "the other selected Session is still deleted"
    );
}

#[test]
fn session_cleanup_says_what_the_selector_kept() {
    for (args, expected) in [
        (
            &["session", "cleanup", "--keep", "9", "--yes"][..],
            "Nothing to delete: --keep 9 keeps every Session.",
        ),
        (
            &["session", "cleanup", "--older-than", "4d", "--yes"][..],
            "Nothing to delete: no Session is older than 4d.",
        ),
    ] {
        let home = Home::new();
        let daemon = home.daemon(|wire| {
            wire.hello(&["session.summaries", "session.delete"]);
            let listed = wire.read("session.summaries");
            wire.reply(&listed, three_sessions());
            wire.hold();
        });
        let output = home.command().args(args).output().unwrap();
        daemon.join().unwrap();
        assert!(output.status.success(), "{args:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{expected}\n"),
            "{args:?}"
        );
    }
}

#[test]
fn session_cleanup_asks_on_a_terminal() {
    for answer in ["n", "y"] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            wire.hello(&["session.summaries", "session.delete"]);
            let listed = wire.read("session.summaries");
            wire.reply(&listed, three_sessions());
            if answer == "y" {
                for expected in ["b", "a"] {
                    let delete = wire.read("session.delete");
                    assert_eq!(delete["params"], require_inactive(expected));
                    wire.reply(&delete, json!({}));
                }
            }
            wire.hold();
        });
        let mut command = home.command();
        command.args(["session", "cleanup", "--keep", "1"]);
        let mut terminal = Terminal::launch_tui(command);
        terminal.until("Delete 2 Sessions? [y/N]");
        terminal.write(format!("{answer}\n").as_bytes());
        terminal.until(if answer == "y" {
            "Deleted a"
        } else {
            "Nothing was deleted."
        });
        assert!(terminal.wait().success(), "{}", terminal.transcript);
        daemon.join().unwrap();
    }
}

#[test]
fn session_cleanup_requires_exactly_one_selector() {
    let home = Home::new();
    for (args, expected) in [
        (
            &["session", "cleanup"][..],
            "Use session cleanup --older-than DURATION or session cleanup --keep N",
        ),
        (
            &["session", "cleanup", "--keep", "1", "--older-than", "3d"][..],
            "Use session cleanup --older-than DURATION or session cleanup --keep N",
        ),
        (
            &["session", "cleanup", "--older-than", "3"][..],
            "--older-than takes a number and a unit d, h or m",
        ),
    ] {
        let output = home.command().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
    }
}

#[test]
fn session_cleanup_rejects_a_duration_the_units_do_not_cover() {
    let home = Home::new();
    for value in ["30日", "d", "30", "", "1w", "3 days"] {
        let output = home
            .command()
            .args(["session", "cleanup", "--older-than", value, "--yes"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "{value:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--older-than takes a number and a unit d, h or m"),
            "{value:?}: {stderr}"
        );
        assert!(output.stdout.is_empty(), "{value:?}");
    }
    assert!(
        !home.0.join("rust/daemon.sock").exists(),
        "a usage error connects to no daemon"
    );
}

#[test]
fn session_cleanup_lists_and_deletes_a_closed_session() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        assert_eq!(listed["params"], json!({"includeClosed": true}));
        wire.reply(
            &listed,
            json!([
                summary("kept", Some("Newest"), HOUR),
                state(summary("closed", None, 3 * HOUR), true, false, 0),
            ]),
        );
        let delete = wire.read("session.delete");
        assert_eq!(delete["params"], require_inactive("closed"));
        wire.reply(&delete, json!({"deleted": true}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "1", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["closed\t-\t3h ago\tclosed", "Deleted closed"],
        "a closed Session is shown as closed and deleted"
    );
}

#[test]
fn session_cleanup_keeps_active_sessions() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(
            &listed,
            json!([
                state(
                    summary("running", Some("Running"), 3 * 24 * HOUR),
                    false,
                    true,
                    0
                ),
                state(
                    summary("attached", Some("Attached"), 4 * 24 * HOUR),
                    false,
                    false,
                    2
                ),
                summary("idle", Some("Idle"), 5 * 24 * HOUR),
            ]),
        );
        let delete = wire.read("session.delete");
        assert_eq!(
            delete["params"],
            require_inactive("idle"),
            "an active Session is never deleted"
        );
        wire.reply(&delete, json!({"deleted": true}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--older-than", "2d", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            "idle\tIdle\t5d ago",
            "Kept (active):",
            "running\tRunning\t3d ago\trunning",
            "attached\tAttached\t4d ago\t2 clients attached",
            "Deleted idle",
        ]
    );
}

#[test]
fn session_cleanup_with_keep_zero_selects_every_inactive_session() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(
            &listed,
            json!([
                state(summary("c", Some("Newest"), HOUR), false, true, 1),
                summary("b", Some("Middle"), 24 * HOUR + HOUR),
                summary("a", None, 3 * 24 * HOUR + HOUR),
            ]),
        );
        for expected in ["b", "a"] {
            let delete = wire.read("session.delete");
            assert_eq!(delete["params"], require_inactive(expected));
            wire.reply(&delete, json!({"deleted": true}));
        }
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "0", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            "b\tMiddle\t1d ago",
            "a\t-\t3d ago",
            "Kept (active):",
            "c\tNewest\t1h ago\trunning, 1 client attached",
            "Deleted b",
            "Deleted a",
        ]
    );
}

#[test]
fn session_cleanup_reports_every_failed_delete() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(
            &listed,
            json!([
                state(summary("c", Some("Newest"), HOUR), false, true, 1),
                summary("b", Some("Middle"), 24 * HOUR + HOUR),
                summary("a", None, 3 * 24 * HOUR + HOUR),
            ]),
        );
        for expected in ["b", "a"] {
            let delete = wire.read("session.delete");
            assert_eq!(delete["params"], require_inactive(expected));
            wire.send(json!({"jsonrpc":"2.0","id":delete["id"],"error":{
                "code":-32000,"message":"fixture storage_failed",
                "data":{"appError":"storage_failed"}}}));
        }
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "0", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    for id in ["b", "a"] {
        assert!(
            stderr.contains(&format!("Cannot delete {id}: fixture storage_failed")),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!("dimcode session delete {id}")),
            "the failed id has a retry command: {stderr}"
        );
    }
    assert!(
        !String::from_utf8(output.stdout)
            .unwrap()
            .contains("Deleted"),
        "no delete succeeded"
    );
}

#[test]
fn session_cleanup_stops_when_the_app_server_is_too_old() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        assert_eq!(listed["params"], json!({"includeClosed": true}));
        wire.send(json!({"jsonrpc":"2.0","id":listed["id"],"error":{
            "code":-32602,"message":"Invalid request parameters",
            "data":{"appError":"invalid_params"}}}));
        let mut line = String::new();
        assert_eq!(
            wire.0.read_line(&mut line).unwrap(),
            0,
            "no delete is sent: {line:?}"
        );
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "1", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(
            "This App Server is too old to clean up Sessions safely; nothing was deleted."
        ),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "no preview and no delete");
}

#[test]
fn session_cleanup_stops_when_a_delete_refuses_require_inactive() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(&listed, json!([summary("b", Some("Middle"), 24 * HOUR)]));
        let delete = wire.read("session.delete");
        assert_eq!(delete["params"], require_inactive("b"));
        wire.send(json!({"jsonrpc":"2.0","id":delete["id"],"error":{
            "code":-32602,"message":"Invalid request parameters",
            "data":{"appError":"invalid_params"}}}));
        let mut line = String::new();
        assert_eq!(
            wire.0.read_line(&mut line).unwrap(),
            0,
            "no further delete is sent: {line:?}"
        );
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "0", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(
            "This App Server is too old to clean up Sessions safely; nothing was deleted."
        ),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn session_cleanup_reports_a_session_already_gone() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(
            &listed,
            json!([
                summary("b", Some("Middle"), 24 * HOUR + HOUR),
                summary("a", None, 3 * 24 * HOUR + HOUR),
            ]),
        );
        let gone = wire.read("session.delete");
        assert_eq!(gone["params"], require_inactive("b"));
        wire.reply(&gone, json!({"deleted": false}));
        let deleted = wire.read("session.delete");
        assert_eq!(deleted["params"], require_inactive("a"));
        wire.reply(&deleted, json!({"deleted": true}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "0", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            "b\tMiddle\t1d ago",
            "a\t-\t3d ago",
            "Already gone: b",
            "Deleted a",
        ]
    );
    assert!(
        output.stderr.is_empty(),
        "an absent Session is not a failure"
    );
}

#[test]
fn session_cleanup_keeps_a_session_the_owner_refuses() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        assert_eq!(listed["params"], json!({"includeClosed": true}));
        wire.reply(
            &listed,
            json!([
                summary("b", Some("Middle"), 24 * HOUR + HOUR),
                summary("a", None, 3 * 24 * HOUR + HOUR),
            ]),
        );
        let busy = wire.read("session.delete");
        assert_eq!(busy["params"], require_inactive("b"));
        wire.send(json!({"jsonrpc":"2.0","id":busy["id"],"error":{
            "code":-32000,"message":"Session is in use: a turn is running",
            "data":{"appError":"session_active"}}}));
        let free = wire.read("session.delete");
        assert_eq!(free["params"], require_inactive("a"));
        wire.reply(&free, json!({"deleted": true}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "0", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            "b\tMiddle\t1d ago",
            "a\t-\t3d ago",
            "Deleted a",
            "Kept (in use at the delete):",
            "b\tMiddle\t1d ago\tSession is in use: a turn is running",
        ],
        "the refusal is kept with the owner's reason, after the deletes"
    );
    assert!(output.stderr.is_empty(), "a refusal is not a failure");
}

#[test]
fn session_cleanup_says_nothing_to_delete_when_the_owner_refuses_every_session() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(&listed, json!([summary("b", Some("Middle"), 24 * HOUR)]));
        let delete = wire.read("session.delete");
        assert_eq!(delete["params"], require_inactive("b"));
        wire.send(json!({"jsonrpc":"2.0","id":delete["id"],"error":{
            "code":-32000,"message":"Session is in use: 1 request or subscription is using it",
            "data":{"appError":"session_active"}}}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "0", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            "b\tMiddle\t1d ago",
            "Kept (in use at the delete):",
            "b\tMiddle\t1d ago\tSession is in use: 1 request or subscription is using it",
            "Nothing to delete: every matching Session is active.",
        ]
    );
}

#[test]
fn session_cleanup_says_nothing_to_delete_when_every_match_is_active() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(
            &listed,
            json!([state(
                summary("c", Some("Running"), 3 * 24 * HOUR),
                false,
                true,
                0
            )]),
        );
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--older-than", "2d", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            "Kept (active):",
            "c\tRunning\t3d ago\trunning",
            "Nothing to delete: every matching Session is active.",
        ]
    );
}

#[test]
fn session_cleanup_selects_only_sessions_resume_lists() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["session.summaries", "session.delete"]);
        let listed = wire.read("session.summaries");
        wire.reply(
            &listed,
            json!([
                origin(summary("internal", Some("Worker"), HOUR), "internal"),
                origin(summary("acp", Some("Editor"), 2 * HOUR), "acp"),
                origin(summary("newest", Some("Newest"), 4 * HOUR), "client"),
                origin(summary("oldest", Some("Oldest"), 3 * 24 * HOUR), "client"),
            ]),
        );
        let delete = wire.read("session.delete");
        assert_eq!(
            delete["params"],
            require_inactive("oldest"),
            "--keep 1 keeps the newest client Session, not a newer internal one"
        );
        wire.reply(&delete, json!({"deleted": true}));
        wire.hold();
    });
    let output = home
        .command()
        .args(["session", "cleanup", "--keep", "1", "--yes"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["oldest\tOldest\t3d ago", "Deleted oldest"]
    );
}
