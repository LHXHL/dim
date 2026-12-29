use super::*;
use dim_agent_runtime::SessionLines;

fn hello(wire: &mut Wire) {
    wire.hello(&["hooks.catalog", "hooks.set_enabled", "hooks.save"]);
}

fn catalog() -> Value {
    json!({
        "userRevision": "user:1",
        "projectsRevision": "user:1",
        "disableAllHooks": false,
        "sources": [
            {"source": "user", "enabled": true, "state": "ok"},
            {"source": "project", "path": "/work/.dimcode/hooks.json", "enabled": false, "state": "ok"},
        ],
        "hooks": [
            {"source": "user", "event": "SessionStart", "matcher": null, "command": "welcome", "timeout": 600, "onFailure": "continue", "async": false, "state": "ok"},
            {"source": "project", "event": "UnknownEvent", "matcher": "read", "command": "guard", "timeout": 600, "onFailure": "continue", "async": false, "state": "unsupported"},
        ],
    })
}

#[test]
fn hooks_list_prints_the_catalog_and_its_source_states() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        assert!(request["params"]["cwd"].is_string());
        let mut listed = catalog();
        listed["sources"].as_array_mut().unwrap().push(json!({"source":"plugin:kit","path":"/work/plugins/kit","enabled":true,"state":"ok"}));
        listed["sources"].as_array_mut().unwrap().push(json!({"source":"plugin:dim-lsp-bridge","enabled":true,"state":"ok"}));
        listed["hooks"].as_array_mut().unwrap().push(json!({"source":"plugin:kit","event":"Stop","matcher":null,"kind":"command","command":"guard","timeout":600,"onFailure":"continue","async":false,"state":"ok"}));
        listed["hooks"].as_array_mut().unwrap().push(json!({"source":"plugin:dim-lsp-bridge","event":"PostToolUse","matcher":"write|edit","kind":"callback","command":null,"timeout":3,"timeoutMs":3000,"onFailure":"continue","async":false,"state":"ok"}));
        listed["truncations"] = json!({"count":1,"last":{"source":"plugin:superpowers","event":"SessionStart","bytes":20480,"limitBytes":16384}});
        wire.reply(&request, listed);
    });
    let output = home.command().args(["hooks", "list"]).output().unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "SessionStart\t*\tuser\tcommand\tenabled\tok\t600s\tcontinue\tsync\twelcome\n\
         UnknownEvent\tread\tproject\tcommand\tdisabled\tunsupported\t600s\tcontinue\tsync\tguard\n\
         Stop\t*\tplugin:kit\tcommand\tenabled\tok\t600s\tcontinue\tsync\tguard\n\
         PostToolUse\twrite|edit\tplugin:dim-lsp-bridge\tcallback\tenabled\tok\t3s\tcontinue\tsync\t—\n"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Columns: event, matcher, source, kind, enablement"),
        "{stderr}"
    );
    assert!(
        stderr.contains("project hooks (/work/.dimcode/hooks.json): disabled"),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "Last hook output truncation (1 total): plugin:superpowers SessionStart (20480 bytes, limit 16384 bytes)."
        ),
        "{stderr}"
    );
}

#[test]
fn plugin_install_reports_hook_handlers_that_will_not_run() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["plugin.install", "hooks.catalog"]);
        let request = wire.read("plugin.install");
        assert!(request["params"]["source"]["path"].is_string());
        wire.reply(&request, json!({"id":"mem","name":"mem","enabled":true}));
        let request = wire.read("hooks.catalog");
        assert_eq!(request["params"], json!({}));
        let mut listed = catalog();
        listed["sources"].as_array_mut().unwrap().push(json!({
            "source": "plugin:mem", "path": "/work/plugins/mem", "enabled": true, "state": "ok",
        }));
        listed["hooks"].as_array_mut().unwrap().extend([
            json!({"source": "plugin:mem", "event": "PreCompact", "matcher": null,
                   "command": "gc", "timeout": 600, "onFailure": "continue",
                   "async": false, "state": "unsupported"}),
            json!({"source": "plugin:mem", "event": "Stop", "matcher": null,
                   "command": "bye", "timeout": 600, "onFailure": "continue",
                   "async": false, "state": "ok"}),
        ]);
        wire.reply(&request, listed);
    });
    let output = home
        .command()
        .args(["plugin", "install", "/work/plugins/mem"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("PreCompact unsupported"), "{stdout}");
    assert!(stdout.contains("See Hooks.md Appendix G"), "{stdout}");
    assert!(!stdout.contains("Stop unsupported"), "{stdout}");
}

#[test]
fn plugin_install_reports_no_handlers_without_a_catalog() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["plugin.install"]);
        let request = wire.read("plugin.install");
        wire.reply(&request, json!({"id":"mem","name":"mem","enabled":true}));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            assert!(!line.contains("hooks.catalog"), "unexpected call: {line}");
            line.clear();
        }
    });
    let output = home
        .command()
        .args(["plugin", "install", "/work/plugins/mem"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("Hook handlers"), "{stdout}");
}

#[test]
fn plugin_install_survives_a_failed_catalog_read() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["plugin.install", "hooks.catalog"]);
        let request = wire.read("plugin.install");
        wire.reply(&request, json!({"id":"mem","name":"mem","enabled":true}));
        let request = wire.read("hooks.catalog");
        assert_eq!(request["params"], json!({}));
    });
    let output = home
        .command()
        .args(["plugin", "install", "/work/plugins/mem"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("install id=mem"), "{stdout}");
    assert!(!stdout.contains("Hook handlers"), "{stdout}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr
            .lines()
            .any(|line| line
                .starts_with("The installed plugin's hook handlers could not be checked:")),
        "{stderr}"
    );
}

#[test]
fn hooks_enable_and_disable_send_the_workspace_and_the_revision() {
    let home = Home::new();
    let project = home.0.join("work");
    fs::create_dir(&project).unwrap();
    let workspace = fs::canonicalize(&project).unwrap();
    let expected = workspace.to_string_lossy().into_owned();
    for enabled in [true, false] {
        let workspace = expected.clone();
        let daemon = home.daemon(move |wire| {
            hello(wire);
            let request = wire.read("hooks.catalog");
            wire.reply(&request, catalog());
            let request = wire.read("hooks.set_enabled");
            assert_eq!(request["params"]["cwd"], workspace);
            assert_eq!(request["params"]["enabled"], enabled);
            assert_eq!(request["params"]["expectedRevision"], "user:1");
            wire.reply(&request, json!({"revision": "user:2"}));
            let request = wire.read("hooks.catalog");
            wire.reply(&request, catalog());
        });
        let output = home
            .command()
            .arg("--cwd")
            .arg(&project)
            .args(["hooks", if enabled { "enable" } else { "disable" }])
            .output()
            .unwrap();
        daemon.join().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout.starts_with(if enabled {
                "Enabled project hooks for "
            } else {
                "Disabled project hooks for "
            }),
            "{stdout}"
        );
        assert!(stdout.contains(&expected), "{stdout}");
        fs::remove_file(home.0.join("rust/daemon.sock")).unwrap();
    }
}

#[test]
fn hooks_enable_reports_the_toggle_when_the_read_after_it_fails() {
    let home = Home::new();
    let project = home.0.join("work");
    fs::create_dir(&project).unwrap();
    let expected = fs::canonicalize(&project)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let workspace = expected.clone();
    let daemon = home.daemon(move |wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, catalog());
        let request = wire.read("hooks.set_enabled");
        assert_eq!(
            request["params"],
            json!({"cwd": workspace, "enabled": true, "expectedRevision": "user:1"})
        );
        wire.reply(&request, json!({"revision": "projects:2"}));
        let request = wire.read("hooks.catalog");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"hooks catalog unavailable",
            "data":{"appError":"hooks_failed"}}}));
    });
    let output = home
        .command()
        .arg("--cwd")
        .arg(&project)
        .args(["hooks", "enable"])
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
        format!("Enabled project hooks for {expected}.\n")
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("hooks catalog unavailable"), "{stderr}");
}

#[test]
fn hooks_toggle_conflict_reads_the_area_again() {
    let home = Home::new();
    let project = home.0.join("work");
    fs::create_dir(&project).unwrap();
    let workspace = fs::canonicalize(&project)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let daemon = home.daemon(move |wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.set_enabled");
        assert_eq!(request["params"]["cwd"], workspace);
        assert_eq!(request["params"]["enabled"], true);
        assert_eq!(request["params"]["expectedRevision"], "projects:1");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"settings changed; read the current version before updating",
            "data":{"appError":"hooks_conflict"}}}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        drains(wire);
    });
    let output = home
        .command()
        .arg("--cwd")
        .arg(&project)
        .args(["hooks", "enable"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "This workspace's hook settings changed since they were read; nothing was written."
        ),
        "{stderr}"
    );
    daemon.join().unwrap();
    fs::remove_file(home.0.join("rust/daemon.sock")).unwrap();
    let (shown, wait_shown) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        hello(wire);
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
                Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                method => panic!("unexpected request {method:?}"),
            }
        }
        wait_shown.recv_timeout(PATIENCE).unwrap();
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.set_enabled");
        assert_eq!(request["params"]["expectedRevision"], "projects:1");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"settings changed; read the current version before updating",
            "data":{"appError":"hooks_conflict"}}}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        drains(wire);
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/hooks\r");
    terminal.until("The user's own document; always in effect.");
    terminal.raw(b"\x1b[B");
    terminal.until("/work/.dimcode/hooks.json");
    terminal.raw(b"\r");
    terminal.until("This workspace's hook settings");
    assert!(
        !terminal.transcript.contains("Enabled project."),
        "the refused toggle writes nothing: {}",
        terminal.transcript
    );
    terminal.leave_command_bar();
    terminal.write(b"/exit\r");
    terminal.until("Bye!");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
}

fn start_hook_session(
    home: &Home,
    binary: &str,
    project: &std::path::Path,
    marker: &std::path::Path,
    expected: &str,
) {
    let endpoint = home.0.join("rust/daemon.sock");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut client = dim_client::Client::connect(&dim_client::ConnectionConfig {
            endpoint,
            server: dim_client::Server {
                program: binary.into(),
                embedded: false,
            },
            profile: None,
            client_kind: "other",
            client_name: "cli_flow hooks-flow",
            protocol_version: 4,
        })
        .await
        .expect("connect to the App Server");
        let created = client
            .rpc("session.create", json!({"cwd": project.to_str().unwrap()}))
            .await
            .expect("create the Session");
        assert!(created["sessionId"].is_string(), "{created}");
        wait_for_hook(marker, expected);
        client
            .rpc("session.close", json!({"sessionId": created["sessionId"]}))
            .await
            .expect("close the Session");
    });
}

fn wait_for_hook(marker: &std::path::Path, expected: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let seen = fs::read_to_string(marker).unwrap_or_default();
        if seen == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the saved document did not reach the next hook point: {seen:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires DIM_TEST_APP_SERVER pointing to the built production App Server"]
fn project_hooks_start_disabled_and_the_user_enables_them() {
    let binary = std::env::var("DIM_TEST_APP_SERVER").unwrap();
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let config = home.0.join("model.json");
    fs::write(
        &config,
        include_str!("../../../dim-agent-aimux/examples/offline.json"),
    )
    .unwrap();
    let project = home.0.join("work");
    fs::create_dir_all(project.join(".dimcode")).unwrap();
    fs::write(
        project.join(".dimcode/hooks.json"),
        json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":"printf 'seen' > hook-ran.txt"}]}]}})
            .to_string(),
    )
    .unwrap();
    let run = |args: &[&str]| {
        home.command()
            .arg("--server")
            .arg(&binary)
            .arg("--model-config")
            .arg(&config)
            .arg("--cwd")
            .arg(&project)
            .args(args)
            .output()
            .unwrap()
    };
    let list = || {
        let output = run(&["hooks", "list"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(
        list(),
        "Stop\t*\tproject\tcommand\tdisabled\tok\t600s\tcontinue\tsync\tprintf 'seen' > hook-ran.txt\n"
    );
    assert!(String::from_utf8_lossy(&run(&["hooks", "list"]).stderr).contains("disabled"));
    let enabled = run(&["hooks", "enable"]);
    assert!(
        enabled.status.success(),
        "{}",
        String::from_utf8_lossy(&enabled.stderr)
    );
    assert!(String::from_utf8_lossy(&enabled.stdout).starts_with("Enabled project hooks for "));
    assert_eq!(
        list(),
        "Stop\t*\tproject\tcommand\tenabled\tok\t600s\tcontinue\tsync\tprintf 'seen' > hook-ran.txt\n"
    );
    fs::write(
        project.join(".dimcode/hooks.json"),
        json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":"printf 'later' > hook-ran.txt"}]}]}})
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        list(),
        "Stop\t*\tproject\tcommand\tenabled\tok\t600s\tcontinue\tsync\tprintf 'later' > hook-ran.txt\n"
    );
    assert!(run(&["hooks", "disable"]).status.success());
    assert_eq!(
        list(),
        "Stop\t*\tproject\tcommand\tdisabled\tok\t600s\tcontinue\tsync\tprintf 'later' > hook-ran.txt\n"
    );
    fs::write(project.join(".dimcode/hooks.json"), "{broken").unwrap();
    let broken = run(&["hooks", "list"]);
    assert!(
        broken.status.success(),
        "{}",
        String::from_utf8_lossy(&broken.stderr)
    );
    assert!(
        String::from_utf8_lossy(&broken.stderr).contains("invalid"),
        "{}",
        String::from_utf8_lossy(&broken.stderr)
    );
    fs::write(
        project.join(".dimcode/hooks.json"),
        json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":"printf 'later' > hook-ran.txt"}]}]}})
            .to_string(),
    )
    .unwrap();
    let document = home.0.join("user-hooks.json");
    fs::write(
        &document,
        json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"printf 'user-one' > user-ran.txt"}]}]}})
            .to_string(),
    )
    .unwrap();
    let saved = run(&["hooks", "set", document.to_str().unwrap()]);
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    assert!(
        String::from_utf8_lossy(&saved.stdout).contains("Saved."),
        "{}",
        String::from_utf8_lossy(&saved.stdout)
    );
    let listed = list();
    assert!(
        listed.contains(
            "SessionStart\t*\tuser\tcommand\tenabled\tok\t600s\tcontinue\tsync\tprintf 'user-one' > user-ran.txt"
        ),
        "{listed}"
    );
    let marker = project.join("user-ran.txt");
    start_hook_session(&home, &binary, &project, &marker, "user-one");
    fs::write(
        &document,
        json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"printf 'user-two' > user-ran.txt"}]}]}})
            .to_string(),
    )
    .unwrap();
    assert!(
        run(&["hooks", "set", document.to_str().unwrap()])
            .status
            .success()
    );
    start_hook_session(&home, &binary, &project, &marker, "user-two");
    assert!(run(&["daemon", "stop"]).status.success());
}

#[test]
fn a_stop_hook_exports_its_session_from_dimcode_home() {
    use dim_agent_capabilities::defaults;
    use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionConfig};
    use dim_agent_types::InputMode;
    use dim_app_server::{ServerConfig, serve};

    let home = Home::new();
    let project = home.0.join("work");
    fs::create_dir(&project).unwrap();
    let exported = home.0.join("export.jsonl");
    let done = home.0.join("export.done");
    let received = home.0.join("received-home");
    let command = format!(
        "printf '%s' \"$DIMCODE_HOME\" > {} && {} export \"$DIM_SESSION_ID\" --output {} && touch {}",
        received.display(),
        env!("CARGO_BIN_EXE_dimcode"),
        exported.display(),
        done.display()
    );
    fs::write(
        home.0.join("hooks.json"),
        json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":command}]}]}}).to_string(),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_hosts(&mut builder);
        defaults::install(&mut builder);
        dim_app_server::plugin_manager::hooks_settings::install(&mut builder);
        dim_agent_capabilities::hooks::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                product_home: Some(home.0.clone()),
                target_home: Some(home.0.join("rust")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let session = server
            .agent()
            .unwrap()
            .create_session(
                SessionConfig {
                    cwd: project.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                Default::default(),
            )
            .await
            .unwrap();
        session
            .submit("go".into(), InputMode::Queue, "main")
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        for _ in 0..500 {
            if done.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(done.exists(), "the Stop hook did not finish its export");
        assert_eq!(
            fs::read_to_string(&received).unwrap_or_default(),
            fs::canonicalize(&home.0).unwrap().to_str().unwrap(),
            "the hook was given the daemon's own product home"
        );
        let text = fs::read_to_string(&exported).unwrap_or_default();
        assert!(
            text.contains(session.id()),
            "the Stop hook did not export the Session: {text}"
        );
        assert!(text.contains("\"type\":\"turn\""), "{text}");
        assert!(text.contains("\"name\":\"end\""), "{text}");
    });
}

fn document_catalog(revision: &str, document: Value) -> Value {
    json!({
        "userRevision": revision,
        "userDocument": document,
        "projectsRevision": "projects:1",
        "disableAllHooks": false,
        "sources": [
            {"source": "user", "enabled": true, "state": "ok"},
            {"source": "project", "path": "/work/.dimcode/hooks.json", "enabled": false, "state": "ok"},
            {"source": "plugin:kit", "path": "/work/plugins/kit", "enabled": true, "state": "ok"},
        ],
        "hooks": [],
    })
}

fn editor(home: &Home, name: &str, body: &str) -> PathBuf {
    let path = home.0.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn edit_command(home: &Home, program: &std::path::Path, args: &[&str]) -> Command {
    let mut command = home.command();
    command
        .env_remove("VISUAL")
        .env("EDITOR", program)
        .args(args);
    command
}

fn drafts(home: &Home) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = match fs::read_dir(home.0.join("edit")) {
        Ok(dir) => dir
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect(),
        Err(_) => Vec::new(),
    };
    paths.sort();
    paths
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
        assert!(!line.contains("\"hooks.save\""), "unexpected write: {line}");
        line.clear();
    }
}

#[test]
fn hooks_edit_writes_what_the_editor_leaves() {
    let home = Home::new();
    let script = editor(
        &home,
        "editor.sh",
        "printf '%s' '{\"hooks\":{\"Stop\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"printf hi\"}]}]}}' > \"$1\"",
    );
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.save");
        assert_eq!(request["params"]["expectedRevision"], "user:1");
        assert_eq!(
            request["params"]["document"]["hooks"]["Stop"][0]["hooks"][0]["command"],
            "printf hi"
        );
        wire.reply(&request, json!({"revision": "user:2"}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:2", json!({"hooks": {}})));
    });
    let mut terminal = Terminal::launch_tui(edit_command(&home, &script, &["hooks", "edit"]));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert!(status.success(), "{}", terminal.transcript);
    assert!(
        terminal.transcript.contains("Saved."),
        "{}",
        terminal.transcript
    );
}

#[test]
fn hooks_edit_writes_nothing_when_the_editor_changes_nothing() {
    let home = Home::new();
    let script = editor(&home, "editor.sh", "exit 0");
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        drains(wire);
    });
    let mut terminal = Terminal::launch_tui(edit_command(&home, &script, &["hooks", "edit"]));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert!(status.success(), "{}", terminal.transcript);
    assert!(
        terminal.transcript.contains("No change."),
        "{}",
        terminal.transcript
    );
    assert!(
        !fs::read_dir(home.0.join("edit")).is_ok_and(|mut dir| dir.any(|_| true)),
        "an unchanged draft is removed"
    );
}

#[test]
fn hooks_edit_keeps_the_users_text_when_it_does_not_parse() {
    let home = Home::new();
    let script = editor(&home, "editor.sh", "printf '%s' '{broken' > \"$1\"");
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        drains(wire);
    });
    let mut terminal = Terminal::launch_tui(edit_command(&home, &script, &["hooks", "edit"]));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert_eq!(status.code(), Some(1), "{}", terminal.transcript);
    let kept = drafts(&home);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        terminal
            .transcript
            .contains(&format!("Your text is kept in {}.", kept[0].display())),
        "{}",
        terminal.transcript
    );
    assert_eq!(fs::read_to_string(&kept[0]).unwrap(), "{broken");
}

#[test]
fn hooks_edit_keeps_the_users_text_when_the_revision_is_stale() {
    let home = Home::new();
    let script = editor(
        &home,
        "editor.sh",
        "printf '%s' '{\"hooks\":{\"Stop\":[]}}' > \"$1\"",
    );
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.save");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"settings changed; read the current version before updating",
            "data":{"appError":"hooks_conflict"}}}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:2", json!({"hooks": {}})));
        drains(wire);
    });
    let mut terminal = Terminal::launch_tui(edit_command(&home, &script, &["hooks", "edit"]));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert_eq!(status.code(), Some(1), "{}", terminal.transcript);
    assert!(
        terminal
            .transcript
            .contains("The user document changed since it was read; nothing was written."),
        "{}",
        terminal.transcript
    );
    let kept = drafts(&home);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        terminal.transcript.contains("Your text is kept in"),
        "{}",
        terminal.transcript
    );
    assert_eq!(
        fs::read_to_string(&kept[0]).unwrap(),
        "{\"hooks\":{\"Stop\":[]}}"
    );
    assert_eq!(
        fs::metadata(&kept[0]).unwrap().permissions().mode() & 0o777,
        0o600,
        "the draft is readable only by the user"
    );
    assert_eq!(
        fs::metadata(home.0.join("edit"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700,
        "the draft directory is enterable only by the user"
    );
}

#[test]
fn hooks_edit_keeps_one_file_per_edit() {
    let home = Home::new();
    for (name, text) in [("first.sh", "{first"), ("second.sh", "{second")] {
        let script = editor(&home, name, &format!("printf '%s' '{text}' > \"$1\""));
        let daemon = home.daemon(|wire| {
            hello(wire);
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
            drains(wire);
        });
        let mut terminal = Terminal::launch_tui(edit_command(&home, &script, &["hooks", "edit"]));
        let status = terminal.wait();
        daemon.join().unwrap();
        assert_eq!(status.code(), Some(1), "{}", terminal.transcript);
        fs::remove_file(home.0.join("rust/daemon.sock")).unwrap();
    }
    let kept = drafts(&home);
    assert_eq!(kept.len(), 2, "{kept:?}");
    let mut texts: Vec<String> = kept
        .iter()
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    texts.sort();
    assert_eq!(texts, ["{first", "{second"]);
}

#[test]
fn hooks_edit_writes_nothing_when_the_editor_exits_non_zero() {
    let home = Home::new();
    let script = editor(&home, "editor.sh", "exit 1");
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        drains(wire);
    });
    let mut terminal = Terminal::launch_tui(edit_command(&home, &script, &["hooks", "edit"]));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert_eq!(status.code(), Some(1), "{}", terminal.transcript);
    assert!(
        terminal
            .transcript
            .contains("The editor exited with status 1. Nothing was written."),
        "{}",
        terminal.transcript
    );
    let kept = drafts(&home);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        terminal
            .transcript
            .contains(&format!("Your text is kept in {}.", kept[0].display())),
        "{}",
        terminal.transcript
    );
}

#[test]
fn hooks_edit_runs_an_editor_path_with_a_space() {
    let home = Home::new();
    let directory = home.0.join("ed itors");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("editor.sh");
    fs::write(
        &path,
        "#!/bin/sh\nprintf '%s' '{\"hooks\":{\"Stop\":[]}}' > \"$1\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.save");
        assert_eq!(request["params"]["expectedRevision"], "user:1");
        wire.reply(&request, json!({"revision": "user:2"}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:2", json!({"hooks": {}})));
    });
    let mut command = home.command();
    command
        .env_remove("VISUAL")
        .env("EDITOR", format!("'{}'", path.display()))
        .args(["hooks", "edit"]);
    let mut terminal = Terminal::launch_tui(command);
    let status = terminal.wait();
    daemon.join().unwrap();
    assert!(status.success(), "{}", terminal.transcript);
    assert!(
        terminal.transcript.contains("Saved."),
        "{}",
        terminal.transcript
    );
}

#[test]
fn hooks_edit_refuses_stdin_that_is_not_a_terminal() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        drains(wire);
    });
    let output = home.command().args(["hooks", "edit"]).output().unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("hooks edit needs a terminal"), "{stderr}");
    assert!(stderr.contains("hooks set PATH"), "{stderr}");
}

#[test]
fn hooks_set_writes_a_file_with_the_revision_read_before_it() {
    let home = Home::new();
    let file = home.0.join("hooks.json");
    fs::write(
        &file,
        json!({"hooks": {"Stop": [{"hooks": []}]}}).to_string(),
    )
    .unwrap();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.save");
        assert_eq!(request["params"]["expectedRevision"], "user:1");
        assert_eq!(
            request["params"]["document"]["hooks"]["Stop"][0]["hooks"],
            json!([])
        );
        wire.reply(&request, json!({"revision": "user:2"}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:2", json!({"hooks": {}})));
    });
    let output = home
        .command()
        .args(["hooks", "set"])
        .arg(&file)
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "Saved.\n");
}

#[test]
fn hooks_set_reads_stdin_and_keeps_it_when_the_write_is_refused() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.save");
        assert_eq!(request["params"]["expectedRevision"], "user:1");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"settings changed; read the current version before updating",
            "data":{"appError":"hooks_conflict"}}}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:2", json!({"hooks": {}})));
        drains(wire);
    });
    let mut child = home
        .command()
        .args(["hooks", "set", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(json!({"hooks": {"Stop": []}}).to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Your text is kept in"), "{stderr}");
    let kept = drafts(&home);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(stderr.contains(&kept[0].display().to_string()), "{stderr}");
    assert_eq!(
        fs::read_to_string(&kept[0]).unwrap(),
        json!({"hooks": {"Stop": []}}).to_string()
    );
}

#[test]
fn tui_hooks_panel_lists_the_sources_and_toggles_the_project() {
    let home = Home::new();
    let (shown, wait_shown) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        hello(wire);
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
                Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                method => panic!("unexpected request {method:?}"),
            }
        }
        wait_shown.recv_timeout(PATIENCE).unwrap();
        let request = wire.read("hooks.catalog");
        assert_eq!(request["params"]["cwd"], "/workspace");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.set_enabled");
        assert_eq!(request["params"]["cwd"], "/workspace");
        assert_eq!(request["params"]["enabled"], true);
        assert_eq!(request["params"]["expectedRevision"], "projects:1");
        wire.reply(&request, json!({"revision": "projects:2"}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        drains(wire);
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/hooks\r");
    terminal.until("read-only");
    terminal.until("The user's own document; always in effect.");
    terminal.raw(b"\x1b[B");
    terminal.until("/work/.dimcode/hooks.json");
    terminal.raw(b"\r");
    terminal.until("Enabled project.");
    terminal.raw(b"\x1b[B");
    terminal.until("Owned by plugin kit.");
    terminal.leave_command_bar();
    terminal.write(b"/exit\r");
    terminal.until("Bye!");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
}

fn missing_catalog() -> Value {
    json!({
        "userRevision": "missing",
        "projectsRevision": "missing",
        "disableAllHooks": false,
        "sources": [
            {"source": "user", "enabled": true, "state": "missing"},
            {"source": "project", "path": "/work/.dimcode/hooks.json", "enabled": false, "state": "missing"},
        ],
        "hooks": [],
    })
}

#[test]
fn a_missing_source_shows_its_path_and_says_there_is_no_hooks_file() {
    let home = Home::new();
    let (shown, wait_shown) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        hello(wire);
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
                Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                method => panic!("unexpected request {method:?}"),
            }
        }
        wait_shown.recv_timeout(PATIENCE).unwrap();
        let request = wire.read("hooks.catalog");
        wire.reply(&request, missing_catalog());
        drains(wire);
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/hooks\r");
    terminal.until("The user's own document; always in effect.");
    terminal.raw(b"\x1b[B");
    terminal.until("/work/.dimcode/hooks.json");
    terminal.until("There is no hooks file there.");
    assert!(
        !terminal.transcript.contains("invalid"),
        "a missing source is not invalid: {}",
        terminal.transcript
    );
    terminal.leave_command_bar();
    terminal.write(b"/exit\r");
    terminal.until("Bye!");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
    fs::remove_file(home.0.join("rust/daemon.sock")).unwrap();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, missing_catalog());
    });
    let output = home.command().args(["hooks", "list"]).output().unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("project hooks (/work/.dimcode/hooks.json): There is no hooks file there."),
        "{stderr}"
    );
}

#[test]
fn tui_hooks_panel_edits_the_user_document() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let script = editor(
            &home,
            "editor.sh",
            "printf '%s' '{\"hooks\":{\"Stop\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"printf hi\"}]}]}}' > \"$1\"",
        );
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            hello(wire);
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
                    Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                    method => panic!("unexpected request {method:?}"),
                }
            }
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
            let request = wire.read("hooks.save");
            assert_eq!(request["params"]["expectedRevision"], "user:1");
            assert_eq!(
                request["params"]["document"]["hooks"]["Stop"][0]["hooks"][0]["command"],
                "printf hi"
            );
            wire.reply(&request, json!({"revision": "user:2"}));
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:2", json!({"hooks": {}})));
            drains(wire);
        });
        let mut command = edit_command(&home, &script, &[]);
        if fullscreen {
            command.arg("--fullscreen");
        }
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        shown.send(()).unwrap();
        terminal.write(b"/hooks\r");
        terminal.until("The user's own document; always in effect.");
        terminal.raw(b"\x05");
        terminal.until("Saved.");
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
    }
}

#[test]
fn tui_hooks_panel_offers_no_edit_without_a_user_document() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            hello(wire);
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
                    Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                    method => panic!("unexpected request {method:?}"),
                }
            }
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("hooks.catalog");
            wire.reply(&request, catalog());
            drains_without_saving(wire);
        });
        let mut command = home.command();
        if fullscreen {
            command.arg("--fullscreen");
        }
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        shown.send(()).unwrap();
        terminal.write(b"/hooks\r");
        terminal.wait_for("Hooks details and closing hint", |tail| {
            let plain = strip_ansi(tail);
            let (_, footer) = plain.split_once("The user's own document; always in effect.")?;
            footer.contains("Esc close").then_some(tail.len())
        });
        let opened = terminal.transcript.clone();
        assert!(
            opened.contains("The user's own document; always in effect."),
            "{opened}"
        );
        assert!(opened.contains("Ctrl+R"), "{opened}");
        assert!(!opened.contains("Ctrl+E"), "no edit is offered: {opened}");
        terminal.raw(b"\x05");
        thread::sleep(Duration::from_millis(200));
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
    }
}

#[test]
fn hooks_edit_and_set_refuse_a_daemon_without_a_user_document() {
    let home = Home::new();
    let script = editor(
        &home,
        "editor.sh",
        "printf '%s' '{\"hooks\":{\"Stop\":[]}}' > \"$1\"",
    );
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, catalog());
        drains_without_saving(wire);
    });
    let mut terminal = Terminal::launch_tui(edit_command(&home, &script, &["hooks", "edit"]));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert_eq!(status.code(), Some(1), "{}", terminal.transcript);
    assert!(
        terminal
            .transcript
            .contains("The daemon reports no hook document to edit."),
        "{}",
        terminal.transcript
    );
    assert!(drafts(&home).is_empty(), "the editor never opened");

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, catalog());
        drains_without_saving(wire);
    });
    let mut child = home
        .command()
        .args(["hooks", "set", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(json!({"hooks": {"Stop": []}}).to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("The daemon reports no hook document to edit."),
        "{stderr}"
    );
    assert!(drafts(&home).is_empty(), "no draft for a refused write");
}

#[test]
fn hooks_set_reports_the_save_when_the_read_after_it_fails() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.save");
        assert_eq!(request["params"]["expectedRevision"], "user:1");
        wire.reply(&request, json!({"revision": "user:2"}));
        let request = wire.read("hooks.catalog");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"hooks catalog unavailable",
            "data":{"appError":"hooks_failed"}}}));
        drains(wire);
    });
    let mut child = home
        .command()
        .args(["hooks", "set", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(json!({"hooks": {"Stop": []}}).to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    daemon.join().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "Saved.\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("hooks catalog unavailable"), "{stderr}");
    assert!(drafts(&home).is_empty(), "the written draft is removed");
}

#[test]
fn hooks_set_reports_a_conflict_when_the_read_after_it_fails() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.save");
        assert_eq!(request["params"]["expectedRevision"], "user:1");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"settings changed; read the current version before updating",
            "data":{"appError":"hooks_conflict"}}}));
        let request = wire.read("hooks.catalog");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"hooks catalog unavailable",
            "data":{"appError":"hooks_failed"}}}));
        drains(wire);
    });
    let mut child = home
        .command()
        .args(["hooks", "set", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(json!({"hooks": {"Stop": []}}).to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("The user document changed since it was read; nothing was written."),
        "{stderr}"
    );
    assert!(stderr.contains("hooks catalog unavailable"), "{stderr}");
    assert!(stderr.contains("Your text is kept in"), "{stderr}");
    assert_eq!(drafts(&home).len(), 1, "the refused draft stays");
}

const ANSWERS_STORED: &str = "case \"$(cat \"$1\")\" in\n\
    *stored*) printf '%s' '{\"hooks\":{\"Stop\":[\"kept\"]}}' > \"$1\";;\n\
    *) printf '%s' '{\"hooks\":{\"Stop\":[\"old\"]}}' > \"$1\";;\n\
    esac";

#[test]
fn tui_hooks_panel_settles_a_write_whose_read_fails() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            hello(wire);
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
                    Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                    method => panic!("unexpected request {method:?}"),
                }
            }
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
            let request = wire.read("hooks.set_enabled");
            assert_eq!(request["params"]["enabled"], true);
            wire.reply(&request, json!({"revision": "projects:2"}));
            let request = wire.read("hooks.catalog");
            wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32000,
                "message":"hooks catalog unavailable",
                "data":{"appError":"hooks_failed"}}}));
            drains(wire);
        });
        let mut command = home.command();
        if fullscreen {
            command.arg("--fullscreen");
        }
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        shown.send(()).unwrap();
        terminal.write(b"/hooks\r");
        terminal.until("The user's own document; always in effect.");
        terminal.raw(b"\x1b[B");
        terminal.until("/work/.dimcode/hooks.json");
        terminal.raw(b"\r");
        terminal.until("Enabled project.");
        terminal.until("hooks catalog unavailable");
        let settled = terminal.transcript.clone();
        assert!(!settled.contains("Disabled project."), "{settled}");
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
        assert_eq!(
            terminal
                .transcript
                .matches("hooks catalog unavailable")
                .count(),
            1,
            "the read error is drawn once: {}",
            terminal.transcript
        );
    }
    for fullscreen in [false, true] {
        let home = Home::new();
        let script = editor(&home, "editor.sh", ANSWERS_STORED);
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            hello(wire);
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
                    Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                    method => panic!("unexpected request {method:?}"),
                }
            }
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
            let request = wire.read("hooks.save");
            assert_eq!(request["params"]["expectedRevision"], "user:1");
            wire.reply(&request, json!({"revision": "user:2"}));
            let request = wire.read("hooks.catalog");
            wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32000,
                "message":"hooks catalog unavailable",
                "data":{"appError":"hooks_failed"}}}));
            let request = wire.read("hooks.catalog");
            wire.reply(
                &request,
                document_catalog("user:9", json!({"hooks": {"Stop": ["stored"]}})),
            );
            let request = wire.read("hooks.save");
            assert_eq!(request["params"]["expectedRevision"], "user:9");
            assert_eq!(
                request["params"]["document"]["hooks"]["Stop"][0],
                json!("kept")
            );
            wire.reply(&request, json!({"revision": "user:10"}));
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:10", json!({"hooks": {}})));
            drains(wire);
        });
        let mut command = edit_command(&home, &script, &[]);
        if fullscreen {
            command.arg("--fullscreen");
        }
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        shown.send(()).unwrap();
        terminal.write(b"/hooks\r");
        terminal.until("The user's own document; always in effect.");
        terminal.raw(b"\x05");
        terminal.until("hooks catalog unavailable");
        let settled = terminal.transcript.clone();
        assert!(settled.contains("Saved."), "{settled}");
        assert!(
            !settled.contains("Your text is kept"),
            "the written draft is not named as kept: {settled}"
        );
        assert!(drafts(&home).is_empty(), "the written draft is removed");
        terminal.raw(b"\x12");
        terminal.until("plugin:kit");
        terminal.raw(b"\x05");
        terminal.until("Saved.");
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
        assert!(drafts(&home).is_empty(), "the written draft is removed");
        assert_eq!(
            terminal
                .transcript
                .matches("hooks catalog unavailable")
                .count(),
            1,
            "the read error is drawn once: {}",
            terminal.transcript
        );
    }
}

#[test]
fn tui_hooks_panel_drops_the_draft_when_the_conflict_read_fails() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let script = editor(&home, "editor.sh", ANSWERS_STORED);
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            hello(wire);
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
                    Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                    method => panic!("unexpected request {method:?}"),
                }
            }
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
            let request = wire.read("hooks.save");
            assert_eq!(request["params"]["expectedRevision"], "user:1");
            wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32000,
                "message":"settings changed; read the current version before updating",
                "data":{"appError":"hooks_conflict"}}}));
            let request = wire.read("hooks.catalog");
            wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32000,
                "message":"hooks catalog unavailable",
                "data":{"appError":"hooks_failed"}}}));
            let request = wire.read("hooks.catalog");
            wire.reply(
                &request,
                document_catalog("user:9", json!({"hooks": {"Stop": ["stored"]}})),
            );
            let request = wire.read("hooks.save");
            assert_eq!(request["params"]["expectedRevision"], "user:9");
            assert_eq!(
                request["params"]["document"]["hooks"]["Stop"][0],
                json!("kept")
            );
            wire.reply(&request, json!({"revision": "user:10"}));
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:10", json!({"hooks": {}})));
            drains(wire);
        });
        let mut command = edit_command(&home, &script, &[]);
        if fullscreen {
            command.arg("--fullscreen");
        }
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        shown.send(()).unwrap();
        terminal.write(b"/hooks\r");
        terminal.until("The user's own document; always in effect.");
        terminal.raw(b"\x05");
        terminal.until("The user document changed since it was read");
        terminal.until("Your text is kept");
        terminal.until("hooks catalog unavailable");
        let settled = terminal.transcript.clone();
        assert!(!settled.contains("Saved."), "{settled}");
        terminal.raw(b"\x12");
        terminal.until("plugin:kit");
        terminal.raw(b"\x05");
        terminal.until("Saved.");
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
        assert_eq!(
            terminal
                .transcript
                .matches("hooks catalog unavailable")
                .count(),
            1,
            "the read error is drawn once: {}",
            terminal.transcript
        );
    }
}

const WITH_MEMORY: &str = "case \"$(cat \"$1\")\" in\n\
    *fresh*) printf '%s' '{\"hooks\":{\"Stop\":[\"reopened\"]}}' > \"$1\";;\n\
    *) printf '%s' '{\"hooks\":{\"Stop\":[\"fresh\"]}}' > \"$1\";;\n\
    esac";

#[test]
fn tui_hooks_panel_keeps_the_users_text_when_the_write_is_refused() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let script = editor(&home, "editor.sh", WITH_MEMORY);
        let (shown, wait_shown) = std::sync::mpsc::channel();
        let daemon = home.daemon(move |wire| {
            hello(wire);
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
                    Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                    method => panic!("unexpected request {method:?}"),
                }
            }
            wait_shown.recv_timeout(PATIENCE).unwrap();
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
            let request = wire.read("hooks.save");
            assert_eq!(request["params"]["expectedRevision"], "user:1");
            wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32000,
                "message":"settings changed; read the current version before updating",
                "data":{"appError":"hooks_conflict"}}}));
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:2", json!({"hooks": {}})));
            let request = wire.read("hooks.save");
            assert_eq!(request["params"]["expectedRevision"], "user:2");
            assert_eq!(
                request["params"]["document"]["hooks"]["Stop"][0],
                json!("fresh")
            );
            wire.reply(&request, json!({"revision": "user:3"}));
            let request = wire.read("hooks.catalog");
            wire.reply(&request, document_catalog("user:3", json!({"hooks": {}})));
            drains(wire);
        });
        let mut command = edit_command(&home, &script, &[]);
        if fullscreen {
            command.arg("--fullscreen");
        }
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        shown.send(()).unwrap();
        terminal.write(b"/hooks\r");
        terminal.until("The user's own document; always in effect.");
        terminal.raw(b"\x05");
        terminal.until("Your text is kept");
        let kept = drafts(&home);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(
            fs::read_to_string(&kept[0]).unwrap(),
            "{\"hooks\":{\"Stop\":[\"fresh\"]}}"
        );
        terminal.raw(b"\x05");
        terminal.until("Saved.");
        terminal.leave_command_bar();
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
        let kept = drafts(&home);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(
            fs::read_to_string(&kept[0]).unwrap(),
            "{\"hooks\":{\"Stop\":[\"fresh\"]}}"
        );
    }
}

#[test]
fn tui_hooks_panel_reopens_the_users_text_after_a_refusal() {
    let home = Home::new();
    let script = editor(&home, "editor.sh", WITH_MEMORY);
    let (shown, wait_shown) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        hello(wire);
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
                Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                method => panic!("unexpected request {method:?}"),
            }
        }
        wait_shown.recv_timeout(PATIENCE).unwrap();
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.save");
        assert_eq!(request["params"]["expectedRevision"], "user:1");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"hooks document is invalid",
            "data":{"appError":"hooks_invalid"}}}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.set_enabled");
        assert_eq!(request["params"]["enabled"], true);
        assert_eq!(request["params"]["expectedRevision"], "projects:1");
        wire.reply(&request, json!({"revision": "projects:2"}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        let request = wire.read("hooks.save");
        assert_eq!(request["params"]["expectedRevision"], "user:1");
        assert_eq!(
            request["params"]["document"]["hooks"]["Stop"][0],
            json!("reopened")
        );
        wire.reply(&request, json!({"revision": "user:2"}));
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:2", json!({"hooks": {}})));
        drains(wire);
    });
    let mut terminal = Terminal::resume_tui(edit_command(&home, &script, &[]));
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/hooks\r");
    terminal.until("The user's own document; always in effect.");
    terminal.raw(b"\x05");
    terminal.until("hooks document is invalid");
    terminal.until("Your text is kept");
    terminal.raw(b"\x1b[B");
    terminal.until("/work/.dimcode/hooks.json");
    terminal.raw(b"\r");
    terminal.until("Enabled project.");
    terminal.raw(b"\x1b[A");
    terminal.raw(b"\x05");
    terminal.until("Saved.");
    terminal.leave_command_bar();
    terminal.write(b"/exit\r");
    terminal.until("Bye!");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
    assert!(drafts(&home).is_empty(), "the written draft is removed");
}

#[test]
fn tui_hooks_panel_writes_nothing_when_the_editor_exits_non_zero() {
    let home = Home::new();
    let script = editor(&home, "editor.sh", "exit 1");
    let (shown, wait_shown) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        hello(wire);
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
                Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                method => panic!("unexpected request {method:?}"),
            }
        }
        wait_shown.recv_timeout(PATIENCE).unwrap();
        let request = wire.read("hooks.catalog");
        wire.reply(&request, document_catalog("user:1", json!({"hooks": {}})));
        drains(wire);
    });
    let mut terminal = Terminal::resume_tui(edit_command(&home, &script, &[]));
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/hooks\r");
    terminal.until("The user's own document; always in effect.");
    terminal.raw(b"\x05");
    terminal.until("The editor exited with status 1. Nothing was written.");
    terminal.until("Your text is kept");
    terminal.leave_command_bar();
    terminal.write(b"/exit\r");
    terminal.until("Bye!");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
    assert_eq!(drafts(&home).len(), 1, "the draft is kept");
}

#[test]
fn hooks_commands_refuse_a_daemon_that_does_not_advertise_them() {
    for verb in ["list", "enable", "set"] {
        let home = Home::new();
        let file = home.0.join("hooks.json");
        fs::write(&file, json!({"hooks": {}}).to_string()).unwrap();
        let args: Vec<&str> = match verb {
            "set" => vec!["hooks", "set", file.to_str().unwrap()],
            verb => vec!["hooks", verb],
        };
        let daemon = home.daemon(|wire| {
            wire.hello(&[]);
            drains(wire);
        });
        let output = home.command().args(&args).output().unwrap();
        daemon.join().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("This daemon cannot manage hooks."),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let home = Home::new();
    let script = editor(&home, "editor.sh", "exit 0");
    let daemon = home.daemon(|wire| {
        wire.hello(&["hooks.catalog"]);
        drains(wire);
    });
    let mut terminal = Terminal::launch_tui(edit_command(&home, &script, &["hooks", "edit"]));
    let status = terminal.wait();
    daemon.join().unwrap();
    assert_eq!(status.code(), Some(1), "{}", terminal.transcript);
    assert!(
        terminal
            .transcript
            .contains("This daemon lists hooks but cannot edit them."),
        "{}",
        terminal.transcript
    );
    assert!(drafts(&home).is_empty(), "the editor never opened");
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["hooks.catalog"]);
        drains(wire);
    });
    let mut child = home
        .command()
        .args(["hooks", "set", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + PATIENCE;
    let waited = loop {
        match child.try_wait().unwrap() {
            Some(status) => break Some(status),
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            None => break None,
        }
    };
    let output = match waited {
        Some(_) => child.wait_with_output().unwrap(),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            daemon.join().unwrap();
            panic!("hooks set - read stdin before refusing the daemon");
        }
    };
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("This daemon lists hooks but cannot edit them."),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(drafts(&home).is_empty(), "no draft for a refused write");
}

#[test]
fn tui_hooks_panel_says_when_the_daemon_cannot_manage_them() {
    let home = Home::new();
    let (shown, wait_shown) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(&[]);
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
                Some("session.context.usage") => wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method","data":{"appError":"unknown_method"}}})),
                method => panic!("unexpected request {method:?}"),
            }
        }
        wait_shown.recv_timeout(PATIENCE).unwrap();
        drains(wire);
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/hooks\r");
    terminal.until("This daemon cannot manage hooks.");
    terminal.leave_command_bar();
    terminal.write(b"/exit\r");
    terminal.until("Bye!");
    assert!(terminal.wait().success());
    daemon.join().unwrap();
}
