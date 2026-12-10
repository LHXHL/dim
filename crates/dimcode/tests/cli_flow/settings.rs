use super::*;

fn hello(wire: &mut Wire) {
    wire.hello(&["settings.sources", "settings.read", "settings.update"]);
}

fn compaction_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "default": {"default": "auto"},
            "models": {"type": "object", "default": {}}
        }
    })
}

fn compaction_listing() -> Value {
    json!({
        "source": "compaction",
        "schema": compaction_schema(),
        "scopes": ["user"],
        "userOnly": true,
        "writeOnly": false
    })
}

fn sources_reply(sources: Value) -> Value {
    json!({"dialect": "https://json-schema.org/draft/2020-12/schema", "sources": sources})
}

fn defaults_document() -> Value {
    json!({"default": "auto", "models": {}})
}

fn custom_document() -> Value {
    json!({"default": "80%", "models": {}})
}

fn read(wire: &mut Wire, source: &str, revision: &str, document: Value) {
    let request = wire.read("settings.read");
    assert_eq!(request["params"]["source"], source);
    assert_eq!(request["params"]["scope"], "user");
    wire.reply(
        &request,
        json!({"revision": revision, "document": document}),
    );
}

fn sources(wire: &mut Wire, listings: Value) {
    let request = wire.read("settings.sources");
    assert_eq!(request["params"], json!({}));
    wire.reply(&request, sources_reply(listings));
}

fn update(wire: &mut Wire, revision: &str, document: Value) -> Value {
    let update = wire.read("settings.update");
    assert_eq!(update["params"]["source"], "compaction");
    assert_eq!(update["params"]["scope"], "user");
    assert_eq!(update["params"]["expectedRevision"], revision);
    assert_eq!(update["params"]["document"], document);
    update
}

fn drains(wire: &mut Wire) {
    let mut line = String::new();
    while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
        line.clear();
    }
}

fn drains_without_saving(wire: &mut Wire) {
    let mut line = String::new();
    while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
        assert!(
            !line.contains("\"settings.update\""),
            "unexpected write: {line}"
        );
        line.clear();
    }
}

fn drains_without_settings(wire: &mut Wire) {
    let mut line = String::new();
    while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
        assert!(!line.contains("\"settings."), "unexpected call: {line}");
        line.clear();
    }
}

fn no_drafts(home: &Home) -> bool {
    !fs::read_dir(home.0.join("edit")).is_ok_and(|mut dir| dir.any(|_| true))
}

fn command(home: &Home) -> Command {
    let mut command = home.command();
    command
        .env("HOME", &home.0)
        .env("XDG_CONFIG_HOME", home.0.join("xdg-config"))
        .env("XDG_DATA_HOME", home.0.join("xdg-data"));
    command
}

fn edit_command(home: &Home, program: &std::path::Path, args: &[&str]) -> Command {
    let mut command = command(home);
    command
        .env_remove("VISUAL")
        .env("EDITOR", program)
        .args(args);
    command
}

fn editor(home: &Home, name: &str, body: &str) -> PathBuf {
    let script = home.0.join(name);
    fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn set_stdin(home: &Home, source: &str, input: &[u8]) -> Output {
    let mut child = command(home)
        .args(["settings", "set", source, "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

fn fed_stdin(home: &Home, source: &str, input: &[u8]) -> (Output, bool) {
    let content = home.0.join("pipe-input");
    fs::write(&content, input).unwrap();
    let mark = home.0.join("pipe-input.done");
    let filler = editor(
        home,
        "filler.sh",
        "dd if=\"$2\" 2>/dev/null && echo done > \"$1\"",
    );
    let mut writer = Command::new(&filler)
        .arg(&mark)
        .arg(&content)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = Stdio::from(writer.stdout.take().unwrap());
    let child = command(home)
        .args(["settings", "set", source, "-"])
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.wait_with_output().unwrap();
    writer.wait().unwrap();
    (output, mark.exists())
}

fn kept_path(stderr: &str) -> Option<PathBuf> {
    stderr
        .split("Your text is kept in ")
        .nth(1)
        .map(|kept| PathBuf::from(kept.trim_end_matches(['.', '\n'])))
}

fn escape_drafts(home: &Home, name: &str) -> Vec<PathBuf> {
    fs::read_dir(&home.0)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|file| file.starts_with(&format!("{name}-")))
        })
        .collect()
}

#[test]
fn settings_help_states_the_config_json_boundary() {
    let home = Home::new();
    let output = command(&home).args(["--help"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("server-shared configuration")
            && text.contains("<home>/config.json")
            && text.contains("dimcode-TUI visual preferences"),
        "{text}"
    );
}

#[test]
fn settings_list_reports_each_source_and_whether_it_diverges() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
    });
    let output = command(&home).args(["settings", "list"]).output().unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "compaction\tat defaults\n"
    );
}

#[test]
fn settings_list_marks_a_document_that_diverges_custom() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            custom_document(),
        );
    });
    let output = command(&home).args(["settings", "list"]).output().unwrap();
    daemon.join().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "compaction\tcustom\n"
    );
}

#[test]
fn settings_bare_lists_as_well() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
    });
    let output = command(&home).args(["settings"]).output().unwrap();
    daemon.join().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "compaction\tat defaults\n"
    );
}

#[test]
fn settings_list_warns_about_the_dead_import_file() {
    let home = Home::new();
    fs::write(home.0.join("compaction.json"), "{}").unwrap();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
    });
    let output = command(&home).args(["settings", "list"]).output().unwrap();
    daemon.join().unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("compaction.json is no longer read"),
        "{stderr}"
    );
}

#[test]
fn settings_list_is_quiet_without_a_dead_file_or_a_native_store() {
    for (legacy, revision) in [
        (false, "native:user/compaction:3"),
        (true, "file:user/compaction:3"),
    ] {
        let home = Home::new();
        if legacy {
            fs::write(home.0.join("compaction.json"), "{}").unwrap();
        }
        let daemon = home.daemon(|wire| {
            hello(wire);
            sources(wire, json!([compaction_listing()]));
            read(wire, "compaction", revision, defaults_document());
        });
        let output = command(&home).args(["settings", "list"]).output().unwrap();
        daemon.join().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stderr, b"", "legacy={legacy}");
    }
}

#[test]
fn settings_get_prints_the_document() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            custom_document(),
        );
    });
    let output = command(&home)
        .args(["settings", "get", "compaction"])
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
        "{\n  \"default\": \"80%\",\n  \"models\": {}\n}\n"
    );
}

#[test]
fn settings_get_reports_the_daemons_unknown_source() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("settings.read");
        wire.send(json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "error": {
                "code": -32602,
                "message": "unknown settings source",
                "data": {"appError": "settings_unknown_source"}
            }
        }));
        drains(wire);
    });
    let output = command(&home)
        .args(["settings", "get", "no-such"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("unknown settings source") && stderr.contains("settings_unknown_source"),
        "{stderr}"
    );
}

#[test]
fn settings_a_daemon_without_the_methods_is_refused() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[]);
        drains_without_settings(wire);
    });
    let output = command(&home)
        .args(["settings", "get", "compaction"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("does not provide settings management"),
        "{stderr}"
    );
}

#[test]
fn settings_set_writes_a_document_from_a_file() {
    let home = Home::new();
    let file = home.0.join("write.json");
    fs::write(&file, r#"{"default":"80%"}"#).unwrap();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
        let update = update(wire, "native:user/compaction:3", json!({"default": "80%"}));
        wire.reply(
            &update,
            json!({"revision": "native:user/compaction:4", "document": custom_document()}),
        );
    });
    let output = command(&home)
        .args(["settings", "set", "compaction", file.to_str().unwrap()])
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
        "compaction: saved\n"
    );
}

#[test]
fn settings_set_writes_stdin_and_keeps_no_draft() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
        let update = update(wire, "native:user/compaction:3", json!({"default": "80%"}));
        wire.reply(
            &update,
            json!({"revision": "native:user/compaction:4", "document": custom_document()}),
        );
    });
    let output = set_stdin(&home, "compaction", br#"{"default":"80%"}"#);
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "compaction: saved\n"
    );
    assert!(no_drafts(&home), "a written stdin document keeps no draft");
}

#[test]
fn settings_set_what_is_stored_writes_nothing() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
        drains_without_saving(wire);
    });
    let file = home.0.join("same.json");
    fs::write(&file, r#"{"models":{}}"#).unwrap();
    let output = command(&home)
        .args(["settings", "set", "compaction", file.to_str().unwrap()])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "No change.\n");
    assert!(no_drafts(&home), "a no-change file input keeps no draft");
}

#[test]
fn settings_set_of_an_unknown_source_never_reads_a_document() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            assert!(
                !line.contains("\"settings.read\""),
                "an unknown source is not read: {line}"
            );
            line.clear();
        }
    });
    let file = home.0.join("write.json");
    fs::write(&file, "{}").unwrap();
    let output = command(&home)
        .args(["settings", "set", "no-such", file.to_str().unwrap()])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("unknown settings source: no-such"),
        "{stderr}"
    );
}

#[test]
fn settings_set_reports_the_conflict_and_keeps_stdins_text() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
        let update = wire.read("settings.update");
        wire.send(json!({
            "jsonrpc": "2.0",
            "id": update["id"],
            "error": {
                "code": -32602,
                "message": "document changed since the read",
                "data": {"appError": "settings_conflict"}
            }
        }));
    });
    let output = set_stdin(&home, "compaction", br#"{"default":"80%"}"#);
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("settings_conflict"), "{stderr}");
    let kept = stderr
        .split("Your text is kept in ")
        .nth(1)
        .unwrap_or_else(|| panic!("{stderr}"));
    let path = PathBuf::from(kept.trim_end_matches(['.', '\n']));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        r#"{"default":"80%"}"#,
        "the stdin draft survives the refusal"
    );
}

#[test]
fn settings_set_refuses_a_malformed_source_without_reading_stdin() {
    let input = vec![b'x'; 1 << 20];
    for source in ["../escape", "a/b", "/tmp/x", "Upper"] {
        let home = Home::new();
        let daemon = home.daemon(|wire| {
            hello(wire);
            drains_without_settings(wire);
        });
        let (output, piped) = fed_stdin(&home, source, &input);
        daemon.join().unwrap();
        assert_eq!(output.status.code(), Some(1), "{source}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains(&format!("invalid settings source: {source}")),
            "{source}: {stderr}"
        );
        assert!(!stderr.contains("Your text is kept in"), "{stderr}");
        assert!(!piped, "{source}: the refusal reads no input");
        assert!(no_drafts(&home), "{source}: no draft is created");
        assert!(
            escape_drafts(&home, "escape").is_empty(),
            "{source}: nothing is written outside the home's edit directory"
        );
    }
}

#[test]
fn settings_set_refuses_an_undeclared_source_without_reading_stdin() {
    let home = Home::new();
    let input = vec![b'x'; 1 << 20];
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            assert!(
                !line.contains("\"settings.read\"") && !line.contains("\"settings.update\""),
                "an undeclared source is neither read nor written: {line}"
            );
            line.clear();
        }
    });
    let (output, piped) = fed_stdin(&home, "no-such", &input);
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("unknown settings source: no-such"),
        "{stderr}"
    );
    assert!(!stderr.contains("Your text is kept in"), "{stderr}");
    assert!(!piped, "the refusal reads no input");
    assert!(no_drafts(&home), "no draft is created");
}

#[test]
fn settings_set_reports_an_unusable_draft_directory_without_reading_stdin() {
    let home = Home::new();
    fs::write(home.0.join("edit"), "in the way").unwrap();
    let input = vec![b'x'; 1 << 20];
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        drains_without_saving(wire);
    });
    let (output, piped) = fed_stdin(&home, "compaction", &input);
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains(&home.0.join("edit").display().to_string()),
        "{stderr}"
    );
    assert!(
        kept_path(&stderr).is_none(),
        "no draft exists for the error to name: {stderr}"
    );
    assert!(!piped, "the failure reads no input");
}

#[test]
fn settings_set_drops_the_partial_draft_a_copy_failure_leaves() {
    let home = Home::new();
    let directory = home.0.join("not-text");
    fs::create_dir(&directory).unwrap();
    let stdin = Stdio::from(fs::File::open(&directory).unwrap());
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            assert!(
                !line.contains("\"settings.read\"") && !line.contains("\"settings.update\""),
                "a failed copy reads and writes nothing: {line}"
            );
            line.clear();
        }
    });
    let output = command(&home)
        .args(["settings", "set", "compaction", "-"])
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("Your text is kept in"),
        "an incomplete draft is not recovery: {stderr}"
    );
    assert!(no_drafts(&home), "the partial draft is removed");
}

#[test]
fn settings_set_refuses_a_malformed_source_with_stdin_still_open() {
    let home = Home::new();
    let holder = editor(&home, "pipe-holder.sh", "read end");
    let mut writer = OwnedChild::spawn(
        Command::new(&holder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped()),
    );
    let stdin = Stdio::from(writer.0.as_mut().unwrap().stdout.take().unwrap());
    let daemon = home.daemon(|wire| {
        hello(wire);
        drains_without_settings(wire);
    });
    let child = command(&home)
        .args(["settings", "set", "Upper", "-"])
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = wait(child);
    daemon.join().unwrap();
    drop(writer);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("invalid settings source: Upper"),
        "{stderr}"
    );
    assert!(!stderr.contains("Your text is kept in"), "{stderr}");
    assert!(no_drafts(&home), "no draft is created");
}

#[test]
fn settings_set_keeps_stdin_bytes_that_are_not_utf8() {
    let home = Home::new();
    let input = b"\xff\xfe{\n";
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        drains_without_saving(wire);
    });
    let output = set_stdin(&home, "compaction", input);
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    let path = kept_path(&stderr).unwrap_or_else(|| panic!("{stderr}"));
    assert!(
        path.starts_with(home.0.join("edit")),
        "the draft stays private: {}",
        path.display()
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        input,
        "the draft is the input byte for byte"
    );
}

#[test]
fn settings_set_keeps_stdin_bytes_that_are_not_json() {
    let home = Home::new();
    let input = b"{broken json\n";
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        drains_without_saving(wire);
    });
    let output = set_stdin(&home, "compaction", input);
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    let path = kept_path(&stderr).unwrap_or_else(|| panic!("{stderr}"));
    assert!(
        path.starts_with(home.0.join("edit")),
        "the draft stays private: {}",
        path.display()
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        input,
        "the draft is the input byte for byte"
    );
}

#[test]
fn settings_set_keeps_stdin_when_the_document_cannot_be_read() {
    let home = Home::new();
    let input = br#"{"default":"80%"}"#;
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        let request = wire.read("settings.read");
        wire.send(json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "error": {
                "code": -32603,
                "message": "the settings store cannot be read"
            }
        }));
        drains(wire);
    });
    let output = set_stdin(&home, "compaction", input);
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the settings store cannot be read"),
        "{stderr}"
    );
    let path = kept_path(&stderr).unwrap_or_else(|| panic!("{stderr}"));
    assert_eq!(
        fs::read(&path).unwrap(),
        input,
        "the draft is the input byte for byte"
    );
}

#[test]
fn settings_set_rejects_a_document_that_is_not_json() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        drains_without_settings(wire);
    });
    let file = home.0.join("broken.json");
    fs::write(&file, "{broken").unwrap();
    let output = command(&home)
        .args(["settings", "set", "compaction", file.to_str().unwrap()])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(fs::read_to_string(&file).unwrap(), "{broken");
}

#[test]
fn settings_edit_needs_a_terminal() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        drains_without_settings(wire);
    });
    let output = command(&home)
        .args(["settings", "edit", "compaction"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("settings edit needs a terminal"),
        "{stderr}"
    );
}

#[test]
fn settings_edit_writes_what_the_editor_leaves() {
    let home = Home::new();
    let script = editor(
        &home,
        "editor.sh",
        "printf '%s' '{\"default\":\"80%\"}' > \"$1\"",
    );
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
        let update = update(wire, "native:user/compaction:3", json!({"default": "80%"}));
        wire.reply(
            &update,
            json!({"revision": "native:user/compaction:4", "document": custom_document()}),
        );
    });
    let mut terminal = Terminal::launch_tui(edit_command(
        &home,
        &script,
        &["settings", "edit", "compaction"],
    ));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert!(status.success(), "{}", terminal.transcript);
    assert!(
        terminal.transcript.contains("compaction: saved"),
        "{}",
        terminal.transcript
    );
    assert!(no_drafts(&home), "a written edit keeps no draft");
}

#[test]
fn settings_edit_writes_nothing_when_the_editor_changes_nothing() {
    let home = Home::new();
    let script = editor(&home, "editor.sh", "exit 0");
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
        drains_without_saving(wire);
    });
    let mut terminal = Terminal::launch_tui(edit_command(
        &home,
        &script,
        &["settings", "edit", "compaction"],
    ));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert!(status.success(), "{}", terminal.transcript);
    assert!(
        terminal.transcript.contains("No change."),
        "{}",
        terminal.transcript
    );
    assert!(no_drafts(&home), "a no-change edit keeps no draft");
}

#[test]
fn settings_edit_keeps_a_draft_that_is_not_json() {
    let home = Home::new();
    let script = editor(&home, "editor.sh", "printf '%s' '{broken' > \"$1\"");
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
        drains_without_saving(wire);
    });
    let mut terminal = Terminal::launch_tui(edit_command(
        &home,
        &script,
        &["settings", "edit", "compaction"],
    ));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert!(!status.success(), "{}", terminal.transcript);
    assert!(
        terminal.transcript.contains("Your text is kept in"),
        "{}",
        terminal.transcript
    );
    let mut drafts: Vec<PathBuf> = fs::read_dir(home.0.join("edit"))
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    assert_eq!(drafts.len(), 1, "the edit draft stays");
    assert_eq!(
        fs::read_to_string(drafts.pop().unwrap()).unwrap(),
        "{broken"
    );
}

#[test]
fn settings_edit_keeps_the_draft_the_server_refuses() {
    let home = Home::new();
    let script = editor(
        &home,
        "editor.sh",
        "printf '%s' '{\"default\":\"80%\"}' > \"$1\"",
    );
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(wire, "compaction", "native:user/compaction:3", defaults_document());
        let update = wire.read("settings.update");
        wire.send(json!({
            "jsonrpc": "2.0",
            "id": update["id"],
            "error": {
                "code": -32602,
                "message": "compaction window must be \"auto\", a positive percentage of at most 100% or a positive token count",
                "data": {"appError": "settings_invalid"}
            }
        }));
        drains(wire);
    });
    let mut terminal = Terminal::launch_tui(edit_command(
        &home,
        &script,
        &["settings", "edit", "compaction"],
    ));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert!(!status.success(), "{}", terminal.transcript);
    assert!(
        terminal.transcript.contains("compaction window must be"),
        "{}",
        terminal.transcript
    );
    assert!(
        terminal.transcript.contains("Your text is kept in"),
        "{}",
        terminal.transcript
    );
    let mut drafts: Vec<PathBuf> = fs::read_dir(home.0.join("edit"))
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    assert_eq!(drafts.len(), 1, "the refused edit keeps its draft");
    assert_eq!(
        fs::read_to_string(drafts.pop().unwrap()).unwrap(),
        r#"{"default":"80%"}"#
    );
}

#[test]
fn settings_reset_writes_the_schema_defaults() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            custom_document(),
        );
        let update = update(
            wire,
            "native:user/compaction:3",
            json!({"default": "auto", "models": {}}),
        );
        wire.reply(
            &update,
            json!({"revision": "native:user/compaction:4", "document": defaults_document()}),
        );
    });
    let output = command(&home)
        .args(["settings", "reset", "compaction"])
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
        "compaction: reset to defaults\n"
    );
}

#[test]
fn settings_reset_reports_a_document_already_at_defaults() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        sources(wire, json!([compaction_listing()]));
        read(
            wire,
            "compaction",
            "native:user/compaction:3",
            defaults_document(),
        );
        drains_without_saving(wire);
    });
    let output = command(&home)
        .args(["settings", "reset", "compaction"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "compaction: already at defaults\n"
    );
}

#[test]
fn settings_commands_round_trip_through_the_real_app_server() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let path = home.0.join("path");
    fs::create_dir_all(&path).unwrap();
    fs::write(home.0.join("compaction.json"), r#"{"default":"75%"}"#).unwrap();
    let run = |args: &[&str], input: Option<&str>| {
        let mut command = command(&home);
        command
            .env("PATH", &path)
            .env_remove("DIMCODE_DEFAULT_PLUGINS")
            .env_remove("DIMCODE_WEB_ASSETS")
            .env_remove("DIM_USER_AGENT")
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        wait(child)
    };
    let list = run(&["settings", "list"], None);
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let stdout = String::from_utf8(list.stdout).unwrap();
    assert!(stdout.contains("compaction\tcustom"), "{stdout}");
    let stderr = String::from_utf8(list.stderr).unwrap();
    assert!(
        stderr.contains("compaction.json is no longer read"),
        "{stderr}"
    );
    let get = run(&["settings", "get", "compaction"], None);
    assert!(
        get.status.success(),
        "{}",
        String::from_utf8_lossy(&get.stderr)
    );
    let document: Value = serde_json::from_slice(&get.stdout).unwrap();
    assert_eq!(document["default"], "75%", "{document}");
    let refused = run(
        &["settings", "set", "compaction", "-"],
        Some(r#"{"default":400000.0}"#),
    );
    assert_eq!(refused.status.code(), Some(1));
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert!(stderr.contains("compaction window must be"), "{stderr}");
    let still = run(&["settings", "get", "compaction"], None);
    let document: Value = serde_json::from_slice(&still.stdout).unwrap();
    assert_eq!(document["default"], "75%", "{document}");
    let saved = run(
        &["settings", "set", "compaction", "-"],
        Some(r#"{"default":"80%"}"#),
    );
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    assert_eq!(
        String::from_utf8(saved.stdout).unwrap(),
        "compaction: saved\n"
    );
    let reset = run(&["settings", "reset", "compaction"], None);
    assert!(
        reset.status.success(),
        "{}",
        String::from_utf8_lossy(&reset.stderr)
    );
    assert_eq!(
        String::from_utf8(reset.stdout).unwrap(),
        "compaction: reset to defaults\n"
    );
    assert!(
        run(&["daemon", "stop"], None).status.success(),
        "the daemon stops"
    );
}
