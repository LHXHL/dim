use super::*;

const PRESET_METHODS: [&str; 2] = ["session.permission.get", "session.permission.update"];
const RULE_METHODS: [&str; 2] = ["permission.rules", "permission.set_rules"];

fn fail(wire: &mut Wire, request: &Value, app_error: &str) {
    wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32000,"message":format!("fixture {app_error}"),"data":{"appError":app_error}}}));
}

fn policy(preset: &str, allowed: &[&str], disallowed: &[&str]) -> Value {
    json!({"preset":preset,"allowedTools":allowed,"disallowedTools":disallowed})
}

fn branch() -> Value {
    json!({"sessionId":"session","branchId":"main"})
}

#[test]
fn tui_resume_writes_the_explicit_permission_on_the_attached_line() {
    for fullscreen in [false, true] {
        for leaf in [false, true] {
            for failure in ["unsupported", "read", "update"] {
                let home = Home::new();
                let daemon = home.daemon(move |wire| {
                    let mut methods = Vec::new();
                    if leaf {
                        methods.push("ui.leaf.2");
                    }
                    if failure != "unsupported" {
                        methods.extend(PRESET_METHODS);
                    }
                    wire.hello(&methods);
                    if failure == "unsupported" {
                        assert_eq!(
                            wire.trailing_request(),
                            None,
                            "a daemon without the preset methods ends the launch before it attaches"
                        );
                        return;
                    }
                    wire.2 = true;
                    let attach = wire.read_any();
                    assert_eq!(
                        attach["method"],
                        json!("session.attach"),
                        "the launch attaches before it adopts --model or writes the preset's line"
                    );
                    let mut record = attach_record(&attach);
                    record["defaultBranch"] = json!({"branchId":"line-1","sequence":5});
                    wire.reply(&attach, record);
                    let mut reads = 0;
                    loop {
                        let request = wire.read_any();
                        match request["method"].as_str().unwrap_or_default() {
                            "session.history" => wire.reply(
                                &request,
                                json!({"events":[],"through":5,"nextAfter":5,"done":true}),
                            ),
                            "session.permission.get" => {
                                assert_eq!(
                                    request["params"],
                                    json!({"sessionId":"session","branchId":"line-1"}),
                                    "the preset is written on the attach reply's line"
                                );
                                reads += 1;
                                if failure == "read" && reads == 2 {
                                    fail(wire, &request, "service_reloading");
                                    break;
                                }
                                wire.reply(
                                    &request,
                                    json!({"version":7,"policy":policy("full-access", &["fixture-tool"], &["blocked"])}),
                                );
                            }
                            "session.permission.update" => {
                                assert_eq!(
                                    request["params"],
                                    json!({"sessionId":"session","branchId":"line-1","expectedVersion":7,
                                        "policy":policy("read-only", &["fixture-tool"], &["blocked"])})
                                );
                                fail(wire, &request, "permission_failed");
                                break;
                            }
                            "session.model.update" => panic!(
                                "a refused preset must not adopt the startup model on any line: {request}"
                            ),
                            "session.context.usage" => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                                "code":-32601,"message":"Unknown method: session.context.usage",
                                "data":{"appError":"unknown_method"}}})),
                            "ui.open" => {
                                wire.reply(&request, json!({"uiId":"ui-1","token":"token-1"}))
                            }
                            "account.providers" => wire.reply(&request, json!([])),
                            "provider.list" => wire.reply(&request, json!({"providers":[]})),
                            other => panic!("unexpected {other}: {request}"),
                        }
                    }
                    while let Some(line) = wire.trailing_request() {
                        let request: Value = serde_json::from_str(&line).unwrap();
                        assert_ne!(
                            request["method"],
                            json!("session.model.update"),
                            "a refused preset must not adopt the startup model on any line"
                        );
                        assert_ne!(
                            request["method"],
                            json!("session.submit"),
                            "a refused explicit permission must not submit"
                        );
                    }
                });
                let mut command = home.command();
                command.args(["--permission", "read-only", "--model", "replacement"]);
                if fullscreen {
                    command.arg("--fullscreen");
                }
                let mut terminal = Terminal::resume_tui(command);
                terminal.until(match failure {
                    "unsupported" => "cannot change a Session's permission preset",
                    "read" => "fixture service_reloading",
                    _ => "fixture permission_failed",
                });
                assert_eq!(terminal.wait().code(), Some(1));
                assert_ne!(terminal.local_mode() & libc::ICANON, 0);
                assert_ne!(terminal.local_mode() & libc::ECHO, 0);
                daemon.join().unwrap();
            }
        }
    }
}

#[test]
fn tui_resume_registers_its_leaf_after_the_launch_preset_is_applied() {
    let home = Home::new();
    let (opened, open_seen) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(&[
            "ui.leaf.2",
            "session.permission.get",
            "session.permission.update",
        ]);
        wire.2 = true;
        let attach = wire.read_any();
        assert_eq!(attach["method"], json!("session.attach"));
        let mut record = attach_record(&attach);
        record["defaultBranch"] = json!({"branchId":"line-1","sequence":5});
        wire.reply(&attach, record);
        let update = loop {
            let request = wire.read_any();
            match request["method"].as_str().unwrap_or_default() {
                "session.history" => wire.reply(
                    &request,
                    json!({"events":[],"through":5,"nextAfter":5,"done":true}),
                ),
                "session.permission.get" => wire.reply(
                    &request,
                    json!({"version":7,"policy":policy("full-access", &[], &[])}),
                ),
                "session.permission.update" => break request,
                "ui.open" => {
                    panic!("the leaf registers before the launch preset is applied: {request}")
                }
                "account.providers" => wire.reply(&request, json!([])),
                "provider.list" => wire.reply(&request, json!({"providers":[]})),
                "session.context.usage" => {
                    wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method: session.context.usage",
                    "data":{"appError":"unknown_method"}}}))
                }
                other => panic!("unexpected {other}: {request}"),
            }
        };
        assert_eq!(update["params"]["policy"]["preset"], json!("read-only"));
        wire.reply(&update, json!({"version":8}));
        let open = wire.read("ui.open");
        wire.reply(&open, json!({"uiId":"ui-1","token":"token-1"}));
        opened.send(()).unwrap();
    });
    let mut command = home.command();
    command.args(["--permission", "read-only"]);
    sized(&mut command, 100, 32);
    let mut terminal = Terminal::resume_tui(command);
    open_seen.recv_timeout(PATIENCE).unwrap();
    home.kill(&terminal);
    terminal.wait();
    daemon.join().unwrap();
}

fn quiet_turn(wire: &mut Wire) {
    let submit = wire.read("session.submit");
    wire.reply(&submit, json!({"event":{}}));
    let idle = wire.read("session.idle");
    wire.end(json!({"turn_id":"turn","status":"completed","reason":"done"}));
    wire.reply(&idle, json!({"sequence":25}));
    wire.detach();
}

#[test]
fn line_permission_controls_keep_tool_lists_report_conflicts_and_reject_unknown_presets() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&PRESET_METHODS);
        wire.created();
        let mut current = policy("read-only", &["read"], &["blocked"]);
        wire.attached_with_policy(json!({"version":1,"policy":current}));
        let read = wire.read("session.permission.get");
        wire.reply(&read, json!({"version":1,"policy":current}));
        let write = wire.read("session.permission.update");
        assert_eq!(
            write["params"]["policy"],
            json!({"preset":"workspace-write","allowedTools":["read"],"disallowedTools":["blocked"]})
        );
        assert_eq!(write["params"]["expectedVersion"], 1);
        fail(wire, &write, "permission_conflict");
        current["disallowedTools"] = json!(["blocked", "new-deny"]);
        let read = wire.read("session.permission.get");
        wire.reply(&read, json!({"version":2,"policy":current}));
        let read = wire.read("session.permission.get");
        wire.reply(&read, json!({"version":2,"policy":current}));
        let write = wire.read("session.permission.update");
        assert_eq!(
            write["params"]["policy"],
            json!({"preset":"workspace-write","allowedTools":["read"],"disallowedTools":["blocked","new-deny"]})
        );
        assert_eq!(write["params"]["expectedVersion"], 2);
        wire.reply(&write, json!({"version":3}));
        current["preset"] = json!("workspace-write");
        let read = wire.read("session.permission.get");
        wire.reply(&read, json!({"version":3,"policy":current}));
        wire.detach();
    });
    let mut terminal = Terminal::launch(home.command());
    terminal.until("\n> ");
    terminal.write(b"/permissions workspace-write\n");
    terminal.until("Run the command again to switch.");
    terminal.until("\n> ");
    terminal.write(b"/permissions workspace-write\n");
    terminal.until("Preset: workspace-write");
    terminal.until("\n> ");
    terminal.write(b"/permissions\n");
    terminal.until("permission: workspace-write");
    terminal.until("\n> ");
    terminal.write(b"/permissions unrestricted\n");
    terminal.until("Unknown permission preset");
    terminal.until("\n> ");
    terminal.write(b"/exit\n");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
}

#[test]
fn tui_permission_flag_overrides_saved_controls_and_invalid_defaults_are_ignored() {
    for fullscreen in [false, true] {
        for explicit in [false, true] {
            let home = Home::new();
            fs::write(
                home.0.join("config.json"),
                if explicit {
                    r#"{"locale":"en","permissionPreset":"full-access","fileAccess":"unrestricted","toolApproval":"bypass"}"#
                } else {
                    r#"{"locale":"en","permissionPreset":"workspace-write","fileAccess":false,"toolApproval":"unknown"}"#
                },
            )
            .unwrap();
            let daemon = home.daemon(move |wire| {
                wire.hello(&PRESET_METHODS);
                let providers = wire.read("account.providers");
                wire.reply(&providers, json!([]));
                let create = wire.created();
                let preset = if explicit {
                    "read-only"
                } else {
                    "workspace-write"
                };
                assert_eq!(
                    create["params"]["permissionPolicy"],
                    json!({"preset":preset})
                );
                let attach = wire.read("session.attach");
                wire.reply(&attach, attach_record(&attach));
                let history = wire.read("session.history");
                wire.reply(
                    &history,
                    json!({"events":[],"through":8,"nextAfter":8,"done":true}),
                );
                let read = wire.read("session.permission.get");
                wire.reply(
                    &read,
                    json!({"version":1,"policy":policy(preset, &[], &[])}),
                );
                let submit = wire.read("session.submit");
                assert_eq!(submit["params"]["text"], "first message");
                wire.reply(&submit, json!({"event":{}}));
                wire.no_context();
                let mut line = String::new();
                while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
                    line.clear();
                }
            });
            let mut command = home.command();
            if fullscreen {
                command.arg("--fullscreen");
            }
            if explicit {
                command.args(["--permission", "read-only"]);
            }
            let mut terminal = Terminal::launch_tui(command);
            terminal.until("Welcome to DIM");
            terminal.write(b"first message\r");
            terminal.until("test / model");
            home.kill(&terminal);
            terminal.wait();
            daemon.join().unwrap();
        }
    }
}

#[test]
fn tui_home_remembers_permissions_without_login_and_applies_them_to_the_first_message() {
    for initial_setup in [false, true] {
        for fullscreen in [false, true] {
            let home = Home::new();
            let daemon = home.daemon(move |wire| {
                let mut features = Vec::new();
                if !initial_setup {
                    features.extend(PRESET_METHODS);
                    features.push("session.create.modelFromSession");
                }
                wire.hello(&features);
                if !initial_setup {
                    let attach = wire.read("session.attach");
                    wire.reply(&attach, attach_record(&attach));
                    let history = wire.read("session.history");
                    wire.reply(
                        &history,
                        json!({"events":[],"through":8,"nextAfter":8,"done":true}),
                    );
                    let read = wire.read("session.permission.get");
                    wire.reply(
                        &read,
                        json!({"version":1,"policy":policy("workspace-write", &[], &[])}),
                    );
                    wire.no_context();
                }
                let providers = wire.read("account.providers");
                wire.reply(&providers, json!([]));
                let create = wire.read("session.create");
                assert_eq!(
                    create["params"]["permissionPolicy"],
                    json!({"preset":"full-access"})
                );
                if !initial_setup {
                    assert_eq!(create["params"]["modelFromSession"], "session");
                }
                wire.reply(
                    &create,
                    json!({"sessionId":"session","sequence":8,"model":{"providerId":"test","modelId":"model"}}),
                );
                let attach = wire.read("session.attach");
                wire.reply(&attach, attach_record(&attach));
                let history = wire.read("session.history");
                wire.reply(
                    &history,
                    json!({"events":[],"through":8,"nextAfter":8,"done":true}),
                );
                if !initial_setup {
                    let read = wire.read("session.permission.get");
                    wire.reply(
                        &read,
                        json!({"version":1,"policy":{"preset":"full-access","allowedTools":[],"disallowedTools":[]}}),
                    );
                }
                let submit = wire.read("session.submit");
                assert_eq!(submit["params"]["text"], "first message");
                wire.reply(&submit, json!({}));
                wire.notice(
                    "session.event",
                    json!({"sessionId":"session","branchId":"main","event":{"id":"input-9","sequence":9,"create_at":1,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"accepted first message"}]},"mode":"queue"}}}),
                );
                for (sequence, name) in [(10, "applied"), (11, "consumed")] {
                    wire.notice(
                        "session.event",
                        json!({"sessionId":"session","branchId":"main","event":{"id":format!("input-{sequence}"),"sequence":sequence,"create_at":1,"type":"input","name":name,"data":{"input_id":"input-9"}}}),
                    );
                }
                wire.no_context();
                wire.hold();
            });
            let mut command = home.command();
            if fullscreen {
                command.arg("--fullscreen");
            }
            if !initial_setup {
                command.args(["--resume", "session"]);
            }
            let mut terminal = Terminal::launch_tui(command);
            terminal.resize(160, 32);
            if initial_setup {
                terminal.until("Welcome to DIM");
            } else {
                terminal.until("test / model");
                terminal.write(b"/new\r");
                terminal.until("─ new session ─");
            }
            let mark = terminal.transcript.len();
            if initial_setup {
                terminal.write(b"\x1b[Z");
                terminal.until("⏵⏵ Auto review");
                terminal.write(b"\x1b[Z");
            } else {
                terminal.write(b"/permissions\r");
                terminal.until("Full access");
                terminal.write(b"\x1b[B\x1b[B\r");
            }
            terminal.until("⏵⏵ Full access");
            let config: Value =
                serde_json::from_str(&fs::read_to_string(home.0.join("config.json")).unwrap())
                    .unwrap();
            assert_eq!(config["permission"], "full-access");
            if !initial_setup {
                assert!(!terminal.transcript[mark..].contains("Sign in with /login"));
            }
            assert!(!terminal.transcript[mark..].contains("New members from main"));
            terminal.write(b"first message\r");
            terminal.until("accepted first message");
            home.kill(&terminal);
            terminal.wait();
            daemon.join().unwrap();
        }
    }
}

#[test]
fn permission_flag_selects_the_new_and_resumed_preset_with_version_checks() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&PRESET_METHODS);
        let create = wire.created();
        assert_eq!(
            create["params"]["permissionPolicy"],
            json!({"preset":"read-only"})
        );
        wire.attached();
        quiet_turn(wire);
    });
    let output = home
        .command()
        .args(["exec", "--permission", "read-only", "-p", "text"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("permission: read-only"));

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&PRESET_METHODS);
        let attach = wire.read("session.attach");
        let mut record = attach_record(&attach);
        record["defaultBranch"] = json!({"branchId":"main","sequence":8});
        wire.reply(&attach, record);
        let get = wire.read("session.permission.get");
        assert_eq!(get["params"], branch());
        wire.reply(
            &get,
            json!({"version":4,"policy":policy("workspace-write", &["fixture-tool"], &["blocked"])}),
        );
        let update = wire.read("session.permission.update");
        assert_eq!(
            update["params"],
            json!({"sessionId":"session","branchId":"main","expectedVersion":4,
                "policy":policy("full-access", &["fixture-tool"], &["blocked"])})
        );
        fail(wire, &update, "permission_conflict");
        let get = wire.read("session.permission.get");
        let mut current = policy("read-only", &[], &[]);
        wire.reply(
            &get,
            json!({"version":6,"policy":current}),
        );
        let update = wire.read("session.permission.update");
        assert_eq!(update["params"]["expectedVersion"], 6);
        current["preset"] = json!("full-access");
        assert_eq!(update["params"]["policy"], current);
        wire.reply(
            &update,
            json!({"version":9,"policy":current}),
        );
        wire.resumed_on("main", 8);
        quiet_turn(wire);
    });
    let output = home
        .command()
        .args([
            "exec",
            "resume",
            "session",
            "--permission",
            "full-access",
            "-p",
            "text",
        ])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("permission: full-access"));

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[
            "session.branches",
            PRESET_METHODS[0],
            PRESET_METHODS[1],
        ]);
        let branches = wire.read("session.branches");
        wire.reply(
            &branches,
            json!({"defaultBranchId":"main","branches":[
                {"branchId":"main","state":"open","head":8},
                {"branchId":"line-1","parentBranchId":"main","branchPoint":1,"state":"open","head":5}]}),
        );
        let attach = wire.read("session.attach");
        let mut record = attach_record(&attach);
        record["defaultBranch"] = json!({"branchId":"line-1","sequence":5});
        wire.reply(&attach, record);
        let get = wire.read("session.permission.get");
        assert_eq!(
            get["params"],
            json!({"sessionId":"session","branchId":"line-1"}),
            "the write follows the attach reply's line, not the directory's"
        );
        wire.reply(
            &get,
            json!({"version":2,"policy":policy("read-only", &[], &[])}),
        );
        wire.resumed_on("line-1", 5);
        quiet_turn(wire);
    });
    let output = home
        .command()
        .args([
            "--resume",
            "session",
            "--permission",
            "read-only",
            "-p",
            "text",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let home = Home::new();
    let daemon = home.daemon(|wire| wire.hello(&[]));
    let output = home
        .command()
        .args([
            "exec",
            "resume",
            "session",
            "--permission",
            "read-only",
            "-p",
            "text",
        ])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cannot change a Session's permission")
    );
}

#[test]
fn interactive_always_allow_writes_rules_retries_conflicts_and_falls_back_to_once() {
    let home = Home::new();
    let (reading, wait_reading) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(&RULE_METHODS);
        wire.created();
        wire.attached();
        let submit = wire.read("session.submit");
        wire.reply(&submit, json!({"event":{}}));
        let idle = wire.read("session.idle");
        let approval = |wire: &mut Wire, id: &str, command: &str| {
            wire.notice("approval.request",json!({"sessionId":"session","branchId":"main","requestId":id,"call":{"name":"exec","input":{"command":command}},"reason":"fixture review"}));
        };
        let answered = |wire: &mut Wire, id: &str, decision: &str| {
            let respond = wire.read("approval.respond");
            assert_eq!(respond["params"]["requestId"], id);
            assert_eq!(respond["params"]["decision"], decision);
            wire.reply(&respond, json!({}));
        };
        let deny_push = json!({"command":"git push","match":"prefix","decision":"deny"});
        let allow_test = json!({"command":"cargo test","match":"prefix","decision":"allow"});
        approval(wire, "first", "cargo test -p fixture");
        let rules = wire.read("permission.rules");
        wire.reply(&rules, json!({"revision":"r1","commandRules":[]}));
        let write = wire.read("permission.set_rules");
        assert_eq!(
            write["params"],
            json!({"expectedRevision":"r1","commandRules":[allow_test]})
        );
        fail(wire, &write, "permission_rules_conflict");
        let rules = wire.read("permission.rules");
        wire.reply(
            &rules,
            json!({"revision":"r2","commandRules":[deny_push]}),
        );
        let write = wire.read("permission.set_rules");
        assert_eq!(
            write["params"],
            json!({"expectedRevision":"r2","commandRules":[deny_push, allow_test]})
        );
        wire.reply(&write, json!({"revision":"r3"}));
        answered(wire, "first", "allow");
        approval(wire, "second", "cargo build --release");
        let rules = wire.read("permission.rules");
        fail(wire, &rules, "permission_rules_failed");
        answered(wire, "second", "allow");
        approval(wire, "third", "cargo test && rm -rf target");
        answered(wire, "third", "deny");
        approval(wire, "fourth", "cargo fmt");
        let rules = wire.read("permission.rules");
        wire.reply(
            &rules,
            json!({"revision":"r3","commandRules":[deny_push, allow_test,
                {"command":"cargo  fmt","match":"exact","decision":"allow"}]}),
        );
        answered(wire, "fourth", "allow");
        approval(wire, "fifth", "cargo clippy");
        let rules = wire.read("permission.rules");
        reading.send(()).unwrap();
        let stop = wire.read("session.stop");
        wire.reply(&rules, json!({"revision":"r3","commandRules":[]}));
        wire.end(json!({"turn_id":"turn","status":"cancelled","reason":"interrupted"}));
        wire.reply(&stop, json!({"sequence":25}));
        wire.reply(&idle, json!({"sequence":25}));
        wire.detach();
    });
    let mut terminal = Terminal::launch(home.command());
    terminal.until("\n> ");
    terminal.write(b"run the checks\n");
    terminal.until("command: cargo test -p fixture");
    terminal.until("Allow once, always, or deny? [y/a/N] ");
    terminal.write(b"a\n");
    terminal.until(
        "Always allow `cargo test -p fixture` (exact). Press Enter, or type its leading words for a prefix rule: ",
    );
    terminal.write(b"cargo test\n");
    terminal.until("[rule saved] allow prefix `cargo test`");
    terminal.until("Allow once, always, or deny? [y/a/N] ");
    terminal.write(b"always\n");
    terminal.until("Always allow `cargo build --release` (exact).");
    terminal.write(b"\n");
    terminal.until("[rule not saved] fixture permission_rules_failed");
    terminal.until("command: cargo build --release");
    terminal.until("Allow once? [y/N] ");
    terminal.write(b"y\n");
    terminal.until("command: cargo test && rm -rf target");
    terminal.until("Allow once? [y/N] ");
    terminal.write(b"a\n");
    terminal.until("command: cargo fmt");
    terminal.until("Allow once, always, or deny? [y/a/N] ");
    terminal.write(b"a\n");
    terminal.until("Always allow `cargo fmt` (exact).");
    terminal.write(b"rustfmt\n");
    terminal.until("Type the command's leading words, or press Enter for the exact rule: ");
    terminal.write(b"\n");
    terminal.until("[rule present] allow exact `cargo fmt`");
    terminal.until("Allow once, always, or deny? [y/a/N] ");
    terminal.write(b"a\n");
    terminal.until("Always allow `cargo clippy` (exact).");
    terminal.write(b"\n");
    wait_reading.recv_timeout(Duration::from_secs(5)).unwrap();
    terminal.signal(libc::SIGINT);
    terminal.until("[rule not saved] the turn was stopped before the rule was written");
    terminal.until("\n> ");
    terminal.write(b"/exit\n");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
}

#[test]
fn interactive_approvals_list_switch_and_edit_rules_with_version_checks() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = PRESET_METHODS.to_vec();
        methods.extend(RULE_METHODS);
        wire.hello(&methods);
        wire.created();
        wire.attached_with_policy(
            json!({"version":0,"policy":policy("workspace-write", &[], &["blocked-tool"])}),
        );
        let state = |wire: &mut Wire, version: u64, preset: &str| {
            let get = wire.read("session.permission.get");
            assert_eq!(get["params"], branch());
            wire.reply(
                &get,
                json!({"version":version,"policy":policy(preset, &[], &["blocked-tool"])}),
            );
        };
        let allow_test = json!({"command":"cargo test","match":"exact","decision":"allow"});
        let deny_push = json!({"command":"git push","match":"prefix","decision":"deny"});
        let allow_make = json!({"command":"make","match":"exact","decision":"allow"});
        let allow_check = json!({"command":"cargo check","match":"exact","decision":"allow"});
        state(wire, 3, "workspace-write");
        let rules = wire.read("permission.rules");
        wire.reply(
            &rules,
            json!({"revision":"r1","commandRules":[allow_test, deny_push]}),
        );
        state(wire, 3, "workspace-write");
        state(wire, 3, "workspace-write");
        let update = wire.read("session.permission.update");
        assert_eq!(
            update["params"],
            json!({"sessionId":"session","branchId":"main","expectedVersion":3,
                "policy":policy("full-access", &[], &["blocked-tool"])})
        );
        fail(wire, &update, "permission_conflict");
        state(wire, 5, "read-only");
        state(wire, 5, "read-only");
        state(wire, 5, "read-only");
        let update = wire.read("session.permission.update");
        assert_eq!(update["params"]["expectedVersion"], 5);
        assert_eq!(
            update["params"]["policy"],
            policy("workspace-write", &[], &["blocked-tool"])
        );
        wire.reply(
            &update,
            json!({"version":10,"policy":policy("workspace-write", &[], &["blocked-tool"])}),
        );
        let write = wire.read("permission.set_rules");
        assert_eq!(
            write["params"],
            json!({"expectedRevision":"r1","commandRules":[deny_push]})
        );
        wire.reply(&write, json!({"revision":"r2"}));
        let write = wire.read("permission.set_rules");
        assert_eq!(
            write["params"],
            json!({"expectedRevision":"r2","commandRules":[]})
        );
        fail(wire, &write, "permission_rules_conflict");
        let rules = wire.read("permission.rules");
        wire.reply(
            &rules,
            json!({"revision":"r4","commandRules":[deny_push, allow_make]}),
        );
        let rules = wire.read("permission.rules");
        wire.reply(
            &rules,
            json!({"revision":"r4","commandRules":[deny_push, allow_make]}),
        );
        let rules = wire.read("permission.rules");
        wire.reply(
            &rules,
            json!({"revision":"r4","commandRules":[deny_push, allow_make]}),
        );
        let write = wire.read("permission.set_rules");
        assert_eq!(
            write["params"],
            json!({"expectedRevision":"r4","commandRules":[deny_push, allow_make, allow_check]})
        );
        wire.reply(&write, json!({"revision":"r5"}));
        let write = wire.read("permission.set_rules");
        assert_eq!(
            write["params"],
            json!({"expectedRevision":"r5","commandRules":[deny_push, allow_make]})
        );
        wire.reply(&write, json!({"revision":"r6"}));
        let deny = |command: &str| json!({"command":command,"match":"exact","decision":"deny"});
        state(wire, 10, "workspace-write");
        let rules = wire.read("permission.rules");
        wire.reply(
            &rules,
            json!({"revision":"r7","commandRules":[deny("alpha"), deny("beta"), deny("gamma")]}),
        );
        let write = wire.read("permission.set_rules");
        assert_eq!(
            write["params"],
            json!({"expectedRevision":"r7","commandRules":[deny("beta"), deny("gamma")]})
        );
        wire.reply(&write, json!({"revision":"r8"}));
        let write = wire.read("permission.set_rules");
        assert_eq!(
            write["params"],
            json!({"expectedRevision":"r8","commandRules":[deny("beta")]})
        );
        wire.reply(&write, json!({"revision":"r9"}));
        let submit = wire.read("session.submit");
        assert_eq!(submit["params"]["text"], "after");
        wire.reply(&submit, json!({"event":{}}));
        let idle = wire.read("session.idle");
        for (sequence, preset) in [(10, "workspace-write"), (11, "full-access")] {
            wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":{"id":format!("permission-{sequence}"),"sequence":sequence,"create_at":1,"type":"permission","name":"changed","data":{"policy":policy(preset, &[], &[])}}}));
        }
        wire.end(json!({"turn_id":"turn","status":"completed","reason":"done"}));
        wire.reply(&idle, json!({"sequence":25}));
        wire.detach();
    });
    let mut terminal = Terminal::launch(home.command());
    terminal.until("permission: workspace-write");
    terminal.until("\n> ");
    terminal.write(b"/approvals\n");
    terminal.until("permission: workspace-write");
    terminal.until("  disallowed tools: blocked-tool");
    terminal.until("Command rules (user scope, every Session):");
    terminal.until("  1  allow  exact   cargo test");
    terminal.until("  2  deny   prefix  git push");
    terminal.until("Usage: /permissions");
    terminal.until("\n> ");
    terminal.write(b"/approvals full-access\n");
    terminal.until("Switch to full-access? [y/N] ");
    terminal.write(b"\n");
    terminal.until("Preset unchanged: workspace-write");
    terminal.until("\n> ");
    terminal.write(b"/approvals full-access\n");
    terminal.until("Switch to full-access? [y/N] ");
    terminal.write(b"y\n");
    terminal.until("The preset changed elsewhere and is now read-only; nothing was changed.");
    terminal.until("\n> ");
    terminal.write(b"/approvals read-only\n");
    terminal.until("Preset is already read-only");
    terminal.until("\n> ");
    terminal.write(b"/permissions workspace-write\n");
    terminal.until("Preset: workspace-write. Lines and members created later from this line inherit it; existing lines and members keep their policies.");
    terminal.until("\n> ");
    terminal.write(b"/approvals remove 1\n");
    terminal.until("Rule removed: allow exact `cargo test`");
    terminal.until("Command rules (user scope, every Session):");
    terminal.until("  1  deny   prefix  git push");
    terminal.until("\n> ");
    terminal.write(b"/approvals remove 1\n");
    terminal.until("Command rules changed since they were listed; nothing was removed.");
    terminal.until("  1  deny   prefix  git push");
    terminal.until("  2  allow  exact   make");
    terminal.until("\n> ");
    terminal.write(b"/approvals deny prefix git push\n");
    terminal.until("Rule already present: deny prefix `git push`");
    terminal.until("\n> ");
    terminal.write(b"/approvals allow exact cargo check\n");
    terminal.until("Rule added: allow exact `cargo check`");
    terminal.until("  3  allow  exact   cargo check");
    terminal.until("\n> ");
    terminal.write(b"/approvals remove 3\n");
    terminal.until("Rule removed: allow exact `cargo check`");
    terminal.until("  2  allow  exact   make");
    terminal.until("\n> ");
    terminal.write(b"/approvals\n");
    terminal.until("  1  deny   exact   alpha");
    terminal.until("  2  deny   exact   beta");
    terminal.until("  3  deny   exact   gamma");
    terminal.until("\n> ");
    terminal.write(b"/approvals remove 1\n");
    terminal.until("Rule removed: deny exact `alpha`");
    terminal.until("  1  deny   exact   beta");
    terminal.until("  2  deny   exact   gamma");
    terminal.until("\n> ");
    terminal.write(b"/approvals remove 2\n");
    terminal.until("Rule removed: deny exact `gamma`");
    terminal.until("  1  deny   exact   beta");
    terminal.until("\n> ");
    terminal.write(b"/approvals allow exact cargo test; rm -rf target\n");
    terminal.until("Error: A command rule needs a simple command");
    terminal.until("\n> ");
    terminal.write(b"/approvals admin\n");
    terminal.until("Error: Unknown permission preset");
    terminal.until("\n> ");
    terminal.write(b"/approvals remove\n");
    terminal.until("Error: Usage: /permissions");
    terminal.until("\n> ");
    terminal.write(b"/approvals remove 9\n");
    terminal.until("Error: No such rule in the last /approvals listing");
    terminal.until("\n> ");
    terminal.write(b"/approval remove\n");
    terminal.until("Error: Usage: /permissions");
    terminal.until("\n> ");
    terminal.write(b"after\n");
    terminal.until("[permission] preset: full-access");
    terminal.until("\n> ");
    terminal.write(b"/exit\n");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
    assert!(
        !terminal
            .transcript
            .contains("[permission] preset: workspace-write"),
        "{}",
        terminal.transcript
    );
}

struct Model {
    address: std::net::SocketAddr,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Model {
    fn start() -> Self {
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => Self::answer(stream),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        });
        Self {
            address,
            stop,
            thread: Some(thread),
        }
    }
    fn answer(stream: std::net::TcpStream) {
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut stream = BufReader::new(stream);
        let mut length = 0;
        loop {
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        stream.read_exact(&mut bytes).unwrap();
        let request: Value = serde_json::from_slice(&bytes).unwrap();
        let last = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rfind(|message| message["role"] == "tool" || is_user_prompt(message))
            .unwrap();
        let text = |content: &Value| match content {
            Value::String(text) => text.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join(""),
            other => other.to_string(),
        };
        let frame = |delta: Value, finish: Value| {
            format!(
                "data: {}\n\n",
                json!({"id":"fixture-response","choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
            )
        };
        let data = if last["role"] == "tool" {
            frame(
                json!({"content":format!("tool said: {}", text(&last["content"]))}),
                json!("stop"),
            )
        } else if let Some(command) = text(&last["content"]).strip_prefix("exec: ") {
            let arguments = json!({"command":command}).to_string();
            frame(
                json!({"tool_calls":[{"index":0,"id":format!("call-{}", uuid::Uuid::new_v4()),"type":"function","function":{"name":"exec","arguments":arguments}}]}),
                Value::Null,
            ) + &frame(json!({}), json!("tool_calls"))
        } else {
            frame(json!({"content":"nothing to run"}), json!("stop"))
        } + "data: [DONE]\n\n";
        write!(
            stream.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
            data.len()
        )
        .unwrap();
        stream.get_mut().flush().unwrap();
    }
    fn config(&self, home: &Home) -> PathBuf {
        let config = home.0.join("model.json");
        fs::write(&config, json!({"defaultModel":{"providerId":"fixture","modelId":"fixture-model"},"providers":[{"id":"fixture","kind":"openai-compatible","apiKeyEnv":"DIM_CLI_TEST_API_KEY","baseUrl":format!("http://{}/v1", self.address),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":128}}]}]}).to_string()).unwrap();
        config
    }
}
impl Drop for Model {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let joined = self.thread.take().unwrap().join();
        if !thread::panicking() {
            joined.unwrap();
        }
    }
}

struct RealDaemon {
    home: Home,
    binary: String,
    config: PathBuf,
    work: PathBuf,
    _model: Model,
}
impl RealDaemon {
    fn start() -> Self {
        let binary = std::env::var("DIM_TEST_APP_SERVER").expect("DIM_TEST_APP_SERVER");
        let home = Home::new();
        let model = Model::start();
        let config = model.config(&home);
        let work = home.0.join("work");
        fs::create_dir(&work).unwrap();
        Self {
            home,
            binary,
            config,
            work,
            _model: model,
        }
    }
    fn command(&self) -> Command {
        let mut command = self.home.command();
        command
            .arg("--server")
            .arg(&self.binary)
            .arg("--model-config")
            .arg(&self.config)
            .arg("--cwd")
            .arg(&self.work)
            .env("DIM_CLI_TEST_API_KEY", "fixture-secret");
        command
    }
    fn run(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let output = self
            .command()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }
}
impl Drop for RealDaemon {
    fn drop(&mut self) {
        let _ = self.run(&["daemon", "stop"]);
        let _ = OwnedDaemon(self.home.0.join("rust/daemon.sock"));
    }
}

#[test]
#[ignore = "requires DIM_TEST_APP_SERVER pointing to the built production App Server"]
fn real_daemon_exec_presets_decide_process_tools_without_automatic_approval() {
    let daemon = RealDaemon::start();
    let (code, _, stderr) = daemon.run(&["exec", "-p", "exec: printf default-ran"]);
    assert_eq!(code, Some(3), "{stderr}");
    assert!(stderr.contains("Interactive approval required"), "{stderr}");
    assert!(!stderr.contains("permission:"), "{stderr}");
    let session = stderr
        .lines()
        .find_map(|line| line.strip_prefix("session: "))
        .unwrap()
        .to_owned();
    let (code, stdout, stderr) = daemon.run(&[
        "exec",
        "--permission",
        "full-access",
        "-p",
        "exec: printf full-ran",
    ]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("tool said:") && stdout.contains("full-ran"),
        "{stdout}"
    );
    assert!(stderr.contains("permission: full-access"), "{stderr}");
    assert!(stderr.contains("[done] exec"), "{stderr}");
    assert!(
        !stderr.contains("Interactive approval required"),
        "{stderr}"
    );
    for (args, marker) in [
        (vec!["--permission", "full-access"], "resumed-ran"),
        (vec![], "kept-ran"),
    ] {
        let prompt = format!("exec: printf {marker}");
        let mut command = vec!["exec", "resume", session.as_str()];
        command.extend(args);
        command.extend(["-p", prompt.as_str()]);
        let (code, stdout, stderr) = daemon.run(&command);
        assert_eq!(code, Some(0), "{stderr}");
        assert!(stdout.contains(marker), "{stdout}");
        assert!(
            !stderr.contains("Interactive approval required"),
            "{stderr}"
        );
    }
    let (code, stdout, stderr) = daemon.run(&[
        "exec",
        "resume",
        &session,
        "--permission",
        "read-only",
        "-p",
        "exec: printf denied-ran",
    ]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("not allowed by the read-only preset"),
        "{stdout}"
    );
    assert!(!stdout.contains("denied-ran"), "{stdout}");
    assert!(
        !stderr.contains("Interactive approval required"),
        "{stderr}"
    );
}

#[test]
#[ignore = "requires DIM_TEST_APP_SERVER pointing to the built production App Server"]
fn real_daemon_always_allow_saves_an_exact_rule_until_approvals_removes_it() {
    let daemon = RealDaemon::start();
    let mut terminal = Terminal::launch(daemon.command());
    terminal.until("permission: workspace-write");
    terminal.until("Ctrl+J: newline");
    terminal.write(b"exec: printf always-ran\n");
    terminal.until("command: printf always-ran");
    terminal.until("Allow once, always, or deny? [y/a/N] ");
    terminal.write(b"a\n");
    terminal.until("Press Enter, or type its leading words for a prefix rule: ");
    terminal.write(b"\n");
    terminal.until("[rule saved] allow exact `printf always-ran`");
    terminal.until("tool said:");
    terminal.editor();
    let mark = terminal.transcript.len();
    terminal.write(b"exec: printf always-ran\n");
    terminal.until("tool said:");
    terminal.editor();
    assert!(
        !terminal.transcript[mark..].contains("[approval]"),
        "{}",
        terminal.transcript
    );
    terminal.write(b"/approvals\n");
    terminal.until("  1  allow  exact   printf always-ran");
    terminal.editor();
    terminal.write(b"/approvals remove 1\n");
    terminal.until("Rule removed: allow exact `printf always-ran`");
    terminal.editor();
    terminal.write(b"/approvals read-only\n");
    terminal.until("Preset: read-only.");
    terminal.editor();
    let mark = terminal.transcript.len();
    terminal.write(b"exec: printf always-ran\n");
    terminal.until("not allowed by the read-only preset");
    terminal.editor();
    assert!(
        !terminal.transcript[mark..].contains("[approval]"),
        "{}",
        terminal.transcript
    );
    terminal.write(b"/permissions read-only\n");
    terminal.until("permission: read-only");
    terminal.editor();
    terminal.write(b"/permissions full-access\n");
    terminal.until("Switch to full-access? [y/N] ");
    terminal.write(b"y\n");
    terminal.until("permission: full-access");
    terminal.editor();
    let mark = terminal.transcript.len();
    terminal.write(b"exec: printf bypass-ran\n");
    terminal.until("tool said: bypass-ran");
    terminal.editor();
    assert!(
        !terminal.transcript[mark..].contains("[approval]"),
        "{}",
        terminal.transcript
    );
    terminal.write(b"/permissions workspace-write\n");
    terminal.until("Preset: workspace-write");
    terminal.editor();
    let mark = terminal.transcript.len();
    terminal.write(b"exec: printf ask-ran\n");
    terminal.until("requires approval for starting processes under the workspace-write preset");
    terminal.until("Allow once, always, or deny? [y/a/N] ");
    terminal.write(b"n\n");
    terminal.editor();
    assert!(
        !terminal.transcript[mark..].contains("tool said: ask-ran"),
        "{}",
        terminal.transcript
    );
    terminal.write(b"/exit\n");
    assert!(terminal.wait().success());
    let (code, _, stderr) = daemon.run(&["exec", "-p", "exec: printf always-ran"]);
    assert_eq!(code, Some(3), "{stderr}");
}

#[test]
fn member_approval_in_line_mode_allows_rejection_during_loading_and_rechecks_an_allow() {
    for reject_loading in [false, true] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            wire.start(false);
            let submit = wire.read("session.submit"); wire.reply(&submit, json!({"event":{}}));
            let idle = wire.read("session.idle");
            wire.notice("approval.request", json!({"sessionId":"session","branchId":"review","requestId":"outer","call":{"name":"member_approval_allow","input":{"approvalId":"route"}},"reason":"Leader permission"}));
            let detail = wire.read("session.collaboration.approval.get");
            let original = json!({"state":"pending","approvalId":"route","descriptor":{"delegationId":"delegation","member":{"agentId":"reviewer","sessionId":"member","branchId":"main"},"requestId":"original","call":{"name":"exec","input":{"command":"cargo test line action"}},"reason":"Member process request"}});
            if !reject_loading {
                wire.reply(&detail, original.clone());
                let refresh = wire.read("session.collaboration.approval.get");
                wire.reply(&refresh, json!({"state":"ended"}));
            }
            let response = wire.read("approval.respond");
            assert_eq!(response["params"], json!({"sessionId":"session","branchId":"review","requestId":"outer","decision":"deny"}));
            wire.reply(&response, json!({}));
            if reject_loading { wire.reply(&detail, original); }
            wire.end(json!({"turn_id":"turn","status":"completed","reason":"end_turn"}));
            wire.reply(&idle, json!({"sequence":9}));
            wire.detach();
        });
        let mut terminal = Terminal::launch(home.command());
        terminal.until("\n> ");
        terminal.write(b"work\n");
        if reject_loading {
            terminal.until("Loading member action");
            terminal.write(b"y\n");
            terminal.until("Loading member action");
            terminal.write(b"n\n");
        } else {
            terminal.until("Leader reason: Leader permission");
            terminal.until("cargo test line action");
            terminal.until("Allow this member action once?");
            terminal.write(b"y\n");
            terminal.until("Member request ended");
        }
        terminal.until("\n> ");
        terminal.write(b"/exit\n");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
    }
}

#[test]
fn member_approval_in_line_mode_shows_target_environment() {
    let home = Home::new();
    let daemon = home.daemon(move |wire| {
        wire.start(false);
        let submit = wire.read("session.submit");
        wire.reply(&submit, json!({"event":{}}));
        let idle = wire.read("session.idle");
        wire.notice(
            "approval.request",
            json!({
                "sessionId": "session",
                "branchId": "review",
                "requestId": "outer",
                "call": {"name": "member_approval_allow", "input": {"approvalId": "route"}},
                "reason": "Leader permission",
                "env": "worker-a"
            }),
        );
        let detail = wire.read("session.collaboration.approval.get");
        let original = json!({
            "state": "pending",
            "approvalId": "route",
            "descriptor": {
                "delegationId": "delegation",
                "member": {"agentId": "reviewer", "sessionId": "member", "branchId": "main"},
                "requestId": "original",
                "call": {"name": "exec", "input": {"command": "cargo test target"}},
                "reason": "Member process request"
            }
        });
        wire.reply(&detail, original.clone());
        let refresh = wire.read("session.collaboration.approval.get");
        wire.reply(&refresh, original);
        let response = wire.read("approval.respond");
        assert_eq!(
            response["params"],
            json!({"sessionId":"session","branchId":"review","requestId":"outer","decision":"allow"})
        );
        wire.reply(&response, json!({}));
        wire.end(json!({"turn_id":"turn","status":"completed","reason":"end_turn"}));
        wire.reply(&idle, json!({"sequence":9}));
        wire.detach();
    });
    let mut terminal = Terminal::launch(home.command());
    terminal.until("\n> ");
    terminal.write(b"work\n");
    terminal.until("[subagent approval] [worker-a]");
    terminal.until("Target environment: worker-a");
    terminal.until("Allow this member action once?");
    terminal.write(b"y\n");
    terminal.until("\n> ");
    terminal.write(b"/exit\n");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
}

fn rules_reply(revision: &str, command_rules: Value) -> Value {
    json!({"revision": revision, "commandRules": command_rules})
}

fn command_rule(decision: &str, matching: &str, command: &str) -> Value {
    json!({"command": command, "match": matching, "decision": decision})
}

#[test]
fn permissions_list_prints_each_rule_and_the_notes_that_read_them() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        let request = wire.read("permission.rules");
        wire.reply(
            &request,
            rules_reply(
                "r1",
                json!([
                    command_rule("allow", "exact", "cargo test -p dim-cli"),
                    command_rule("deny", "prefix", "git push"),
                ]),
            ),
        );
    });
    let output = home
        .command()
        .args(["permissions", "list"])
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
        "allow\texact\tcargo test -p dim-cli\ndeny\tprefix\tgit push\n"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Columns: decision, match, command."),
        "{stderr}"
    );
    assert!(stderr.contains("deny wins over allow"), "{stderr}");

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        let request = wire.read("permission.rules");
        wire.reply(&request, rules_reply("r1", json!([])));
    });
    let output = home
        .command()
        .args(["permissions", "list"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("No command rule is configured."),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        let request = wire.read("permission.rules");
        wire.reply(
            &request,
            rules_reply(
                "r1",
                json!([command_rule("deny", "prefix", "git\npush\tnow")]),
            ),
        );
    });
    let output = home
        .command()
        .args(["permissions", "list"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "deny\tprefix\tgit push now\n"
    );
}

#[test]
fn permissions_add_appends_the_document_and_names_the_rule() {
    let home = Home::new();
    let path = home.0.join("rule.json");
    fs::write(
        &path,
        r#"{"command":"git  push","match":"prefix","decision":"deny"}"#,
    )
    .unwrap();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        let read = wire.read("permission.rules");
        wire.reply(
            &read,
            rules_reply(
                "r1",
                json!([command_rule("allow", "exact", "cargo test -p dim-cli")]),
            ),
        );
        let write = wire.read("permission.set_rules");
        assert_eq!(write["params"]["expectedRevision"], "r1");
        assert_eq!(
            write["params"]["commandRules"],
            json!([
                command_rule("allow", "exact", "cargo test -p dim-cli"),
                command_rule("deny", "prefix", "git push"),
            ])
        );
        wire.reply(&write, json!({"revision": "r2"}));
    });
    let output = home
        .command()
        .args(["permissions", "add"])
        .arg(&path)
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
        "Rule added: deny prefix `git push`.\n"
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn permissions_add_reports_a_rule_that_is_already_present() {
    let home = Home::new();
    let path = home.0.join("rule.json");
    fs::write(
        &path,
        r#"{"command":"git  push","match":"prefix","decision":"deny"}"#,
    )
    .unwrap();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        for _ in 0..2 {
            let read = wire.read("permission.rules");
            wire.reply(
                &read,
                rules_reply("r1", json!([command_rule("deny", "prefix", "git push")])),
            );
        }
    });
    let output = home
        .command()
        .args(["permissions", "add"])
        .arg(&path)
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
        "Rule already present: deny prefix `git push`.\n"
    );
}

#[test]
fn permissions_remove_takes_the_whole_rule_as_one_argument() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        let read = wire.read("permission.rules");
        wire.reply(
            &read,
            rules_reply(
                "r1",
                json!([
                    command_rule("allow", "exact", "cargo test -p dim-cli"),
                    command_rule("deny", "prefix", "git push"),
                ]),
            ),
        );
        let write = wire.read("permission.set_rules");
        assert_eq!(write["params"]["expectedRevision"], "r1");
        assert_eq!(
            write["params"]["commandRules"],
            json!([command_rule("allow", "exact", "cargo test -p dim-cli")])
        );
        wire.reply(&write, json!({"revision": "r2"}));
    });
    let output = home
        .command()
        .args(["permissions", "remove", "deny prefix git push"])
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
        "Rule removed: deny prefix `git push`.\n"
    );
}

#[test]
fn permissions_add_refuses_an_invalid_rule_document() {
    for (name, document) in [
        (
            "separator",
            json!({"command": "git push; rm -rf /", "match": "prefix", "decision": "deny"}),
        ),
        (
            "empty",
            json!({"command": "", "match": "prefix", "decision": "deny"}),
        ),
    ] {
        let home = Home::new();
        let daemon = home.daemon(|wire| {
            wire.hello(&RULE_METHODS);
            let mut line = String::new();
            while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
                assert!(
                    !line.contains("\"permission.rules\"")
                        && !line.contains("\"permission.set_rules\""),
                    "a refused rule document sends no request: {line}"
                );
                line.clear();
            }
        });
        let path = home.0.join(format!("{name}.json"));
        fs::write(&path, document.to_string()).unwrap();
        let output = home
            .command()
            .args(["permissions", "add"])
            .arg(&path)
            .output()
            .unwrap();
        daemon.join().unwrap();
        assert_eq!(output.status.code(), Some(1), "{name}");
        assert!(output.stdout.is_empty(), "{name}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("A command rule needs a simple command without"),
            "{name}: {stderr}"
        );
        assert!(stderr.contains("Your text is kept in"), "{name}: {stderr}");
    }
}

#[test]
fn permissions_remove_matches_a_stored_rule_by_its_words() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        let read = wire.read("permission.rules");
        wire.reply(
            &read,
            rules_reply(
                "r1",
                json!([
                    command_rule("allow", "exact", "cargo test -p dim-cli"),
                    command_rule("deny", "prefix", "git   push"),
                ]),
            ),
        );
        let write = wire.read("permission.set_rules");
        assert_eq!(write["params"]["expectedRevision"], "r1");
        assert_eq!(
            write["params"]["commandRules"],
            json!([command_rule("allow", "exact", "cargo test -p dim-cli")])
        );
        wire.reply(&write, json!({"revision": "r2"}));
    });
    let output = home
        .command()
        .args(["permissions", "remove", "deny prefix git push"])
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
        "Rule removed: deny prefix `git   push`.\n"
    );
}

#[test]
fn permissions_remove_refuses_a_rule_that_is_no_longer_listed() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        let read = wire.read("permission.rules");
        wire.reply(
            &read,
            rules_reply(
                "r2",
                json!([command_rule("allow", "exact", "cargo test -p dim-cli")]),
            ),
        );
    });
    let output = home
        .command()
        .args(["permissions", "remove", "deny prefix git push"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("That command rule is no longer listed; nothing was removed."),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn permissions_remove_keeps_a_rule_another_client_added() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        let read = wire.read("permission.rules");
        wire.reply(
            &read,
            rules_reply(
                "r2",
                json!([
                    command_rule("deny", "prefix", "git push"),
                    command_rule("deny", "exact", "rm -rf /"),
                ]),
            ),
        );
        let write = wire.read("permission.set_rules");
        assert_eq!(write["params"]["expectedRevision"], "r2");
        assert_eq!(
            write["params"]["commandRules"],
            json!([command_rule("deny", "exact", "rm -rf /")])
        );
        wire.reply(&write, json!({"revision": "r3"}));
    });
    let output = home
        .command()
        .args(["permissions", "remove", "deny prefix git push"])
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
        "Rule removed: deny prefix `git push`.\n"
    );
}

#[test]
fn permissions_remove_reports_a_write_another_client_raced() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&RULE_METHODS);
        let read = wire.read("permission.rules");
        wire.reply(
            &read,
            rules_reply("r1", json!([command_rule("deny", "prefix", "git push")])),
        );
        let write = wire.read("permission.set_rules");
        fail(wire, &write, "permission_rules_conflict");
        let read = wire.read("permission.rules");
        wire.reply(&read, rules_reply("r2", json!([])));
    });
    let output = home
        .command()
        .args(["permissions", "remove", "deny prefix git push"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Command rules changed since they were read; nothing was removed."),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn permissions_needs_the_rule_methods() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[]);
    });
    let output = home
        .command()
        .args(["permissions", "list"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("This daemon cannot manage command rules."),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn permissions_refuse_a_read_only_daemon_but_still_list() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["permission.rules"]);
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            assert!(!line.contains("permission."), "unexpected request: {line}");
            line.clear();
        }
    });
    let output = home
        .command()
        .args(["permissions", "remove", "deny prefix git push"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("This daemon lists command rules but cannot remove them."),
        "{stderr}"
    );

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["permission.rules"]);
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            assert!(!line.contains("permission."), "unexpected request: {line}");
            line.clear();
        }
    });
    let missing = home.0.join("missing-rule.json");
    let output = home
        .command()
        .args(["permissions", "add"])
        .arg(&missing)
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("This daemon lists command rules but cannot add them."),
        "{stderr}"
    );
    assert!(!stderr.contains("missing-rule.json"), "{stderr}");

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["permission.rules"]);
        let request = wire.read("permission.rules");
        wire.reply(
            &request,
            rules_reply("r1", json!([command_rule("deny", "prefix", "git push")])),
        );
    });
    let output = home
        .command()
        .args(["permissions", "list"])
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
        "deny\tprefix\tgit push\n"
    );
}

fn rules_start(wire: &mut Wire) {
    wire.hello(&RULE_METHODS);
    let attach = wire.read("session.attach");
    wire.reply(&attach, attach_record(&attach));
    let history = wire.read("session.history");
    wire.reply(
        &history,
        json!({"events":[],"through":8,"nextAfter":8,"done":true}),
    );
    for _ in 0..2 {
        let request = wire.read_any();
        match request["method"].as_str() {
            Some("account.providers") => wire.reply(&request, json!([])),
            Some("session.context.usage") => wire
                .send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
            method => panic!("unexpected request {method:?}"),
        }
    }
}

fn rules_drain(wire: &mut Wire) {
    let mut line = String::new();
    while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
        line.clear();
    }
}

fn open_command_rules(terminal: &mut Terminal) {
    terminal.write(b"/permissions\r");
    terminal.until("Workspace write");
    for _ in 0..5 {
        terminal.raw(b"\x1b[B");
    }
    terminal.until("User-wide command rules.");
    terminal.raw(b"\r");
}

fn rules_editor(home: &Home) -> PathBuf {
    let path = home.0.join("rules-editor.sh");
    fs::write(
        &path,
        "#!/bin/sh\nprintf '%s' '{\"command\":\"git status\",\"match\":\"exact\",\"decision\":\"deny\"}' > \"$1\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn tui_permissions_panel_lists_command_rules_and_returns() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            rules_start(wire);
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("permission.rules");
            wire.reply(
                &request,
                rules_reply(
                    "r1",
                    json!([
                        command_rule("allow", "exact", "cargo test -p dim-cli"),
                        command_rule("deny", "prefix", "git push"),
                        command_rule(
                            "deny",
                            "prefix",
                            "cargo run --example a-command-wider-than-the-panel \
                             --features wide-tail",
                        ),
                    ]),
                ),
            );
            rules_drain(wire);
        });
        let mut command = home.command();
        if fullscreen {
            command.arg("--fullscreen");
        }
        sized(&mut command, 80, 24);
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        shown.send(()).unwrap();
        open_command_rules(&mut terminal);
        terminal.until("allow exact cargo test -p dim-cli");
        terminal.until("deny prefix git push");
        terminal.until("Matches only this command.");
        terminal.until("Allows a simple command that would otherwise ask.");
        terminal.until("Applies in every Session, in every workspace.");
        terminal.until("Ctrl+N");
        terminal.until("Ctrl+X");
        for _ in 0..2 {
            terminal.raw(b"\x1b[B");
        }
        terminal.until("wide-tail");
        terminal.raw(b"\x1b");
        terminal.until("Workspace write");
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
    }
}

#[test]
fn tui_permissions_panel_adds_and_removes_command_rules() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let program = rules_editor(&home);
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            rules_start(wire);
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("permission.rules");
            wire.reply(
                &request,
                rules_reply(
                    "r1",
                    json!([
                        command_rule("allow", "exact", "cargo test -p dim-cli"),
                        command_rule("deny", "prefix", "git push"),
                    ]),
                ),
            );
            let request = wire.read("permission.rules");
            wire.reply(
                &request,
                rules_reply(
                    "r1",
                    json!([
                        command_rule("allow", "exact", "cargo test -p dim-cli"),
                        command_rule("deny", "prefix", "git push"),
                    ]),
                ),
            );
            let request = wire.read("permission.set_rules");
            assert_eq!(request["params"]["expectedRevision"], "r1");
            assert_eq!(
                request["params"]["commandRules"],
                json!([
                    command_rule("allow", "exact", "cargo test -p dim-cli"),
                    command_rule("deny", "prefix", "git push"),
                    command_rule("deny", "exact", "git status"),
                ])
            );
            wire.reply(&request, json!({"revision": "r2"}));
            let request = wire.read("permission.rules");
            wire.reply(
                &request,
                rules_reply(
                    "r2",
                    json!([
                        command_rule("allow", "exact", "cargo test -p dim-cli"),
                        command_rule("deny", "prefix", "git push"),
                        command_rule("deny", "exact", "git status"),
                    ]),
                ),
            );
            let request = wire.read("permission.set_rules");
            assert_eq!(request["params"]["expectedRevision"], "r2");
            assert_eq!(
                request["params"]["commandRules"],
                json!([
                    command_rule("deny", "prefix", "git push"),
                    command_rule("deny", "exact", "git status"),
                ])
            );
            wire.reply(&request, json!({"revision": "r3"}));
            rules_drain(wire);
        });
        let mut command = home.command();
        command.env_remove("VISUAL").env("EDITOR", &program);
        if fullscreen {
            command.arg("--fullscreen");
        }
        let mut terminal = Terminal::resume_tui(command);
        terminal.resize(160, 32);
        terminal.until("test / model");
        shown.send(()).unwrap();
        open_command_rules(&mut terminal);
        terminal.until("allow exact cargo test -p dim-cli");
        terminal.raw(b"\x0e");
        terminal.until("deny exact git status");
        terminal.until("Rule added: deny exact `git status`.");
        terminal.raw(b"\x18");
        terminal.until("allow exact cargo test -p dim-cli? Enter confirm");
        terminal.raw(b"\r");
        terminal.until("Rule removed: allow exact `cargo test -p dim-cli`.");
        terminal.raw(b"\x1b");
        thread::sleep(Duration::from_millis(200));
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
    }
}

fn inplace_editor(home: &Home, seen: &std::path::Path) -> PathBuf {
    let path = home.0.join("inplace-editor.sh");
    fs::write(
        &path,
        format!("#!/bin/sh\ncp \"$1\" '{}'\n", seen.display()),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn tui_permissions_panel_opens_a_placeholder_template() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let seen = home.0.join("template.json");
        let program = inplace_editor(&home, &seen);
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            rules_start(wire);
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("permission.rules");
            wire.reply(
                &request,
                rules_reply("r1", json!([command_rule("deny", "prefix", "git push")])),
            );
            let mut line = String::new();
            while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
                assert!(
                    !line.contains("\"permission.set_rules\"")
                        && !line.contains("\"permission.rules\""),
                    "an unchanged template sends no request: {line}"
                );
                line.clear();
            }
        });
        let mut command = home.command();
        command.env_remove("VISUAL").env("EDITOR", &program);
        if fullscreen {
            command.arg("--fullscreen");
        }
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        shown.send(()).unwrap();
        open_command_rules(&mut terminal);
        terminal.until("deny prefix git push");
        terminal.raw(b"\x0e");
        terminal.until("No change.");
        let template: Value = serde_json::from_str(&fs::read_to_string(&seen).unwrap()).unwrap();
        assert_eq!(template["command"], "replace-with-a-command", "{template}");
        assert_eq!(template["match"], "prefix", "{template}");
        assert_eq!(template["decision"], "deny", "{template}");
        terminal.raw(b"\x1b");
        thread::sleep(Duration::from_millis(200));
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
    }
}

#[test]
fn tui_permissions_panel_reports_a_raced_remove() {
    let home = Home::new();
    let (shown, wait_shown) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        rules_start(wire);
        wait_shown.recv_timeout(PATIENCE).unwrap();
        let request = wire.read("permission.rules");
        wire.reply(
            &request,
            rules_reply("r1", json!([command_rule("deny", "prefix", "git push")])),
        );
        let request = wire.read("permission.rules");
        wire.reply(
            &request,
            rules_reply("r1", json!([command_rule("deny", "prefix", "git push")])),
        );
        let write = wire.read("permission.set_rules");
        fail(wire, &write, "permission_rules_conflict");
        let request = wire.read("permission.rules");
        wire.reply(&request, rules_reply("r2", json!([])));
        rules_drain(wire);
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    shown.send(()).unwrap();
    open_command_rules(&mut terminal);
    terminal.until("deny prefix git push");
    terminal.raw(b"\x18");
    terminal.until("deny prefix git push? Enter confirm");
    terminal.raw(b"\r");
    terminal.until("No entries.");
    terminal.until("Command rules changed since they were read; nothing was removed.");
    terminal.raw(b"\x1b");
    thread::sleep(Duration::from_millis(200));
    terminal.leave_command_bar();
    terminal.write(b"/exit\r");
    terminal.until("Bye!");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
}

#[test]
fn tui_permissions_panel_shows_a_rule_written_elsewhere_on_the_next_read() {
    let home = Home::new();
    let (shown, wait_shown) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        rules_start(wire);
        wait_shown.recv_timeout(PATIENCE).unwrap();
        let request = wire.read("permission.rules");
        wire.reply(
            &request,
            rules_reply(
                "r1",
                json!([command_rule("allow", "exact", "cargo test -p dim-cli")]),
            ),
        );
        let request = wire.read("permission.rules");
        wire.reply(
            &request,
            rules_reply(
                "r1",
                json!([
                    command_rule("allow", "exact", "cargo test -p dim-cli"),
                    command_rule("deny", "prefix", "npm publish"),
                ]),
            ),
        );
        rules_drain(wire);
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    shown.send(()).unwrap();
    open_command_rules(&mut terminal);
    terminal.until("allow exact cargo test -p dim-cli");
    let mark = terminal.transcript.len();
    assert!(
        !terminal.transcript[mark..].contains("deny prefix npm publish"),
        "the panel does not read the list without a reload: {}",
        terminal.transcript
    );
    terminal.raw(b"\x12");
    terminal.until("deny prefix npm publish");
    terminal.until("Reloaded.");
    terminal.raw(b"\x1b");
    thread::sleep(Duration::from_millis(200));
    terminal.leave_command_bar();
    terminal.write(b"/exit\r");
    terminal.until("Bye!");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
}

#[test]
fn tui_permissions_arguments_open_the_panel_and_are_not_ignored() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            rules_start(wire);
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("permission.rules");
            thread::sleep(Duration::from_secs(3));
            wire.reply(
                &request,
                rules_reply("r1", json!([command_rule("deny", "prefix", "git push")])),
            );
            rules_drain(wire);
        });
        let mut command = home.command();
        if fullscreen {
            command.arg("--fullscreen");
        }
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        shown.send(()).unwrap();
        terminal.write(b"/permissions allow prefix npm test\r");
        terminal.until("Use the line prompt or dimcode permissions.");
        terminal.until("deny prefix git push");
        terminal.until("Use the line prompt or dimcode permissions.");
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
    }
}
