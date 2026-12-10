use super::*;

#[test]
fn models_reports_account_discovery_failure_instead_of_an_empty_list() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[]);
        let attach = wire.read("session.attach");
        wire.reply(&attach, attach_record(&attach));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        wire.no_context();
        let providers = wire.read("account.providers");
        wire.reply(&providers, json!([]));
        let models = wire.read("provider.models.query");
        wire.send(json!({"jsonrpc":"2.0","id":models["id"],"error":{
            "code":-32000,"message":"Account discovery is unavailable","data":{"appError":"account_unavailable"}}}));
        wire.hold();
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    terminal.write(b"/models\r");
    terminal.until("Account discovery is unavailable");
    home.kill(&terminal);
    terminal.wait();
    daemon.join().unwrap();
}

fn hello(wire: &mut Wire) {
    wire.hello(&[
        "provider.management",
        "provider.management.list",
        "provider.models.set_enabled",
        "provider.models.edit",
        "provider.models.create",
        "provider.models.delete",
        "provider.models.reset",
        "provider.refresh",
    ]);
}

#[test]
fn tui_connect_disabled_provider_refreshes_its_model_management_panel() {
    for fullscreen in [false, true] {
        let home = Home::new();
        let daemon = home.daemon(|wire| {
            wire.hello(&[
                "provider.management",
                "provider.management.list",
                "provider.create",
                "provider.update",
                "provider.probe",
                "provider.refresh",
            ]);
            let attach = wire.read("session.attach");
            wire.reply(&attach, attach_record(&attach));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            wire.no_context();
            let accounts = wire.read("account.providers");
            wire.reply(&accounts, json!([]));
            let mut record = json!({
                "providerId":"fixture", "source":"custom", "displayName":"Fixture",
                "enabled":false, "version":3, "preferences":{}, "actions":["refresh"],
                "connection":{"driverKind":"new-api-router", "auth":{"type":"bearer"},
                    "baseUrl":"https://fixture.invalid/v1", "credentialConfigured":true},
                "models":[]
            });
            let listed = wire.read("provider.management.list");
            assert_eq!(listed["params"], json!({}));
            wire.reply(&listed, json!({"providers":[record],"errors":[]}));
            for _ in 0..2 {
                let area = wire.read("provider.management");
                assert_eq!(area["params"], json!({"providerId":"fixture"}));
                wire.reply(&area, json!({"providers":[record],"errors":[]}));
            }
            let refresh = wire.read("provider.refresh");
            assert_eq!(refresh["params"], json!({"providerId":"fixture"}));
            wire.reply(&refresh, json!({}));
            let reread = wire.read("provider.management");
            assert_eq!(reread["params"], json!({"providerId":"fixture"}));
            let mut fresh = model("fresh", "Fresh catalog model", "default", true, &[]);
            fresh["unavailableReason"] = json!("provider_unavailable");
            record["version"] = json!(4);
            record["models"] = json!([fresh]);
            wire.reply(&reread, json!({"providers":[record],"errors":[]}));
            wire.hold();
        });
        let mut command = home.command();
        if fullscreen {
            command.arg("--fullscreen");
        }
        sized(&mut command, 100, 32);
        let mut terminal = Terminal::resume_tui(command);
        terminal.until("test / model");
        terminal.write(b"/connect\r");
        terminal.until("Fixture");
        terminal.raw(b"\r");
        terminal.until("Enable provider");
        terminal.until("Edit models");
        terminal.raw(b"\x1b[B\x1b[B\x1b[B\r");
        terminal.until("Models · Fixture");
        terminal.raw(b"\x12");
        terminal.until("Fresh catalog model");
        terminal.until("unavailable");
        home.kill(&terminal);
        terminal.wait();
        daemon.join().unwrap();
    }
}

fn model(id: &str, name: &str, source: &str, enabled: bool, actions: &[&str]) -> Value {
    json!({
        "model": {
            "modelId": id,
            "displayName": name,
            "status": "active",
            "capabilities": {
                "modalities": ["text"],
                "toolCalling": true,
                "streaming": true,
                "structuredOutput": true,
                "vision": false,
                "audio": false,
                "reasoning": false,
                "contextWindow": 128000,
                "maxOutputTokens": 16384
            }
        },
        "source": source,
        "enabled": enabled,
        "endpoint": "openai-compatible",
        "actions": actions,
    })
}

fn provider(models: Value, version: u64) -> Value {
    json!({"providers": [{
        "providerId": "fixture",
        "displayName": "Fixture",
        "version": version,
        "actions": ["models.create", "models.edit", "models.delete", "models.reset",
                    "models.set_enabled", "preferences.update", "refresh"],
        "connection": {"driverKind": "new-api-router"},
        "models": models,
    }]})
}

fn models(flash_enabled: bool) -> Value {
    json!([
        model(
            "flash",
            "Flash",
            "default",
            flash_enabled,
            &["set_enabled", "edit"]
        ),
        model(
            "custom",
            "Custom",
            "user",
            true,
            &["set_enabled", "edit", "delete"]
        ),
        model(
            "tuned",
            "Tuned",
            "override",
            true,
            &["set_enabled", "edit", "reset"]
        ),
    ])
}

#[test]
fn models_area_verbs_write_through_the_management_methods() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("provider.management");
        assert_eq!(request["params"], json!({"providerId": "fixture"}));
        wire.reply(&request, provider(models(false), 3));
        let request = wire.read("provider.models.set_enabled");
        assert_eq!(
            request["params"],
            json!({"providerId": "fixture", "expectedVersion": 3,
                "modelIds": ["flash", "custom", "tuned"]})
        );
        wire.reply(&request, json!({"models": []}));
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 4));
    });
    let output = home
        .command()
        .args(["models", "fixture", "enable", "flash"])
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
        "Enabled Flash.\n"
    );

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 3));
        let request = wire.read("provider.models.set_enabled");
        assert_eq!(
            request["params"],
            json!({"providerId": "fixture", "expectedVersion": 3,
                "modelIds": ["custom", "tuned"]})
        );
        wire.reply(&request, json!({"models": []}));
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(false), 4));
    });
    let output = home
        .command()
        .args(["models", "fixture", "disable", "flash"])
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
        "Disabled Flash.\n"
    );

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 3));
        let request = wire.read("provider.models.delete");
        assert_eq!(
            request["params"],
            json!({"providerId": "fixture", "expectedVersion": 3, "modelId": "custom"})
        );
        wire.reply(&request, json!({"models": []}));
        let request = wire.read("provider.management");
        let mut after = models(true);
        after
            .as_array_mut()
            .unwrap()
            .retain(|model| model["model"]["modelId"] != json!("custom"));
        wire.reply(&request, provider(after, 4));
    });
    let output = home
        .command()
        .args(["models", "fixture", "remove", "custom"])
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
        "Removed custom.\n"
    );

    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 3));
        let request = wire.read("provider.models.reset");
        assert_eq!(
            request["params"],
            json!({"providerId": "fixture", "expectedVersion": 3, "modelId": "tuned"})
        );
        wire.reply(&request, json!({"models": []}));
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 4));
    });
    let output = home
        .command()
        .args(["models", "fixture", "remove", "tuned"])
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
        "Reset Tuned to its catalog entry.\n"
    );

    let home = Home::new();
    let path = home.0.join("added.json");
    fs::write(
        &path,
        r#"{"modelId":"new","displayName":"New model","status":"active","capabilities":{
            "modalities":["text"],"toolCalling":true,"streaming":true,
            "structuredOutput":true,"vision":false,"audio":false,"reasoning":false}}"#,
    )
    .unwrap();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 3));
        let request = wire.read("provider.models.create");
        assert_eq!(request["params"]["providerId"], "fixture");
        assert_eq!(request["params"]["expectedVersion"], 3);
        assert_eq!(request["params"]["model"]["modelId"], "new");
        assert_eq!(request["params"]["model"]["displayName"], "New model");
        wire.reply(&request, json!({"models": []}));
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 4));
    });
    let output = home
        .command()
        .args(["models", "fixture", "add", path.to_str().unwrap()])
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
        "Added New model.\n"
    );
}

fn unavailable_models() -> Value {
    let mut models = models(true);
    models[0]["unavailableReason"] = json!("limits_undeclared");
    models[0]["actions"] = json!(["edit"]);
    models
}

#[test]
fn models_area_refuses_a_toggle_the_set_does_not_govern() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("provider.management");
        wire.reply(&request, provider(unavailable_models(), 3));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
    let output = home
        .command()
        .args(["models", "fixture", "enable", "flash"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stdout).unwrap().is_empty(),
        "a refused toggle reports no applied line"
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr
            .contains("flash is unavailable (limits_undeclared); its enablement is kept as it is."),
        "{stderr}"
    );
}

#[test]
fn models_area_shows_the_owner_error_for_an_unreadable_provider() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        let request = wire.read("provider.management");
        wire.reply(
            &request,
            json!({"providers": [], "errors": [{"providerId": "fixture",
                "message": "The Provider record could not be read: checksum mismatch"}]}),
        );
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
    let output = home
        .command()
        .args(["models", "fixture", "inspect", "flash"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("checksum mismatch"), "{stderr}");
    assert!(!stderr.contains("No provider has that id."), "{stderr}");
}

#[test]
fn models_uses_each_saved_interface_language() {
    for (locale, expected) in [
        ("en", "Disabled flash."),
        ("zh-CN", "已禁用 flash。"),
        ("ja", "flash を無効にしました。"),
        ("ko", "flash을(를) 비활성화했습니다."),
        ("zh-Hant", "已停用 flash。"),
        ("id", "flash dinonaktifkan."),
        ("de", "flash deaktiviert."),
        ("fr", "flash désactivé."),
        ("es", "flash desactivado."),
        ("pt-BR", "flash desativado."),
        ("pt-PT", "flash desativado."),
    ] {
        let home = Home::new();
        fs::write(
            home.0.join("config.json"),
            json!({"locale":locale}).to_string(),
        )
        .unwrap();
        let daemon = home.daemon(|wire| {
            hello(wire);
            let request = wire.read("provider.management");
            wire.reply(&request, provider(models(true), 3));
            let request = wire.read("provider.models.set_enabled");
            assert_eq!(
                request["params"],
                json!({"providerId":"fixture","expectedVersion":3,"modelIds":["custom","tuned"]}),
                "every locale sends the same frame"
            );
            wire.reply(&request, json!({}));
            let request = wire.read("provider.management");
            wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32000,"message":"the provider is unavailable"}}));
        });
        let output = home
            .command()
            .args(["models", "fixture", "disable", "flash"])
            .output()
            .unwrap();
        daemon.join().unwrap();
        assert!(output.status.success(), "{locale}: {output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{expected}\n"),
            "{locale}"
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("the provider is unavailable"),
            "{locale}: {stderr}"
        );
    }
}

#[test]
fn models_names_the_kind_the_daemon_cannot_serve() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&["provider.management"]);
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
    let output = home
        .command()
        .args(["models", "fixture", "disable", "flash"])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("This daemon lists models but cannot toggle them."),
        "{stderr}"
    );
}

#[test]
fn models_area_set_writes_the_revision_it_read_and_only_the_changed_fields() {
    let home = Home::new();
    let path = home.0.join("flash.json");
    fs::write(
        &path,
        json!({
            "displayName": "Renamed",
            "contextWindow": 128000,
            "maxOutputTokens": 16384,
            "toolCalling": true,
            "vision": false,
            "reasoning": {"supported": false}
        })
        .to_string(),
    )
    .unwrap();
    let daemon = home.daemon(|wire| {
        hello(wire);
        for _ in 0..2 {
            let request = wire.read("provider.management");
            wire.reply(&request, provider(models(true), 3));
        }
        let request = wire.read("provider.models.edit");
        assert_eq!(
            request["params"],
            json!({"providerId": "fixture", "expectedVersion": 3, "modelId": "flash",
                "edit": {"displayName": "Renamed"}})
        );
        wire.reply(&request, json!({"models": []}));
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 4));
    });
    let output = home
        .command()
        .args(["models", "fixture", "set", "flash", path.to_str().unwrap()])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "Saved Flash.\n");

    let home = Home::new();
    let path = home.0.join("flash.json");
    let kept = path.display().to_string();
    fs::write(
        &path,
        json!({
            "displayName": "Renamed",
            "contextWindow": 128000,
            "maxOutputTokens": 16384,
            "toolCalling": true,
            "vision": false,
            "reasoning": {"supported": false}
        })
        .to_string(),
    )
    .unwrap();
    let daemon = home.daemon(|wire| {
        hello(wire);
        for _ in 0..2 {
            let request = wire.read("provider.management");
            wire.reply(&request, provider(models(true), 3));
        }
        let request = wire.read("provider.models.edit");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"Provider version changed; reread before retrying",
            "data":{"appError":"provider_conflict"}}}));
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 4));
    });
    let output = home
        .command()
        .args(["models", "fixture", "set", "flash", path.to_str().unwrap()])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("The models changed since they were read; nothing was written."),
        "{stderr}"
    );
    assert!(stderr.contains(&kept), "{stderr}");
}

#[test]
fn models_area_add_keeps_the_text_when_the_id_exists() {
    let home = Home::new();
    let path = home.0.join("added.json");
    let kept = path.display().to_string();
    fs::write(
        &path,
        r#"{"modelId":"flash","displayName":"Flash again","status":"active","capabilities":{
            "modalities":["text"],"toolCalling":true,"streaming":true,
            "structuredOutput":true,"vision":false,"audio":false,"reasoning":false}}"#,
    )
    .unwrap();
    let daemon = home.daemon(move |wire| {
        hello(wire);
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 3));
        let request = wire.read("provider.models.create");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"Model already exists",
            "data":{"appError":"provider_conflict"}}}));
        let request = wire.read("provider.management");
        wire.reply(&request, provider(models(true), 3));
    });
    let output = home
        .command()
        .args(["models", "fixture", "add", path.to_str().unwrap()])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Model already exists"), "{stderr}");
    assert!(stderr.contains(&kept), "{stderr}");
    assert!(output.stdout.is_empty());
}

#[test]
fn tui_models_area_keeps_a_refresh_whose_read_fails() {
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
        let request = wire.read("provider.models.query");
        wire.reply(
            &request,
            picker_page("test", "Test", json!({"catalog":{"version":3,"disabledModelIds":[],"models":[{
                "id":"flash","name":"Flash","capabilities":{
                    "modalities":["text"],"toolCalling":true,"streaming":true,
                    "structuredOutput":true,"vision":false,"audio":false,
                    "reasoning":false,"contextWindow":128000,"maxOutputTokens":16384}}]}})),
        );
        let area = json!({"providers": [{
            "providerId": "test",
            "displayName": "Test",
            "version": 3,
            "actions": ["models.create", "models.edit", "models.delete", "models.reset",
                        "models.set_enabled", "preferences.update", "refresh"],
            "connection": {"driverKind": "new-api-router"},
            "models": [{
                "model": {
                    "modelId": "flash",
                    "displayName": "flash",
                    "status": "active",
                    "capabilities": {
                        "modalities": ["text"], "toolCalling": true, "streaming": true,
                        "structuredOutput": true, "vision": false, "audio": false,
                        "reasoning": false, "contextWindow": 128000, "maxOutputTokens": 16384
                    }
                },
                "source": "default",
                "enabled": true,
                "endpoint": "openai-compatible",
                "actions": ["set_enabled", "edit"]
            }]
        }]});
        let request = wire.read("provider.management");
        wire.reply(&request, area.clone());
        let request = wire.read("provider.management");
        wire.reply(&request, area);
        let request = wire.read("provider.refresh");
        wire.reply(&request, json!({}));
        let request = wire.read("provider.management");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,"message":"management read failed"}}));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/models\r");
    terminal.until("Test / flash");
    terminal.raw(b"\t\r\r");
    terminal.until("Models · Test");
    terminal.raw(b"\x12");
    terminal.until("Refreshed the models.");
    terminal.until("management read failed");
    home.kill(&terminal);
    terminal.wait();
    daemon.join().unwrap();
}

fn capabilities() -> Value {
    json!({
        "modalities": ["text"],
        "toolCalling": true,
        "streaming": true,
        "structuredOutput": true,
        "vision": false,
        "audio": false,
        "reasoning": false,
        "contextWindow": 128000,
        "maxOutputTokens": 16384
    })
}

fn picker_catalog() -> Value {
    json!({"catalog": {"version": 3, "disabledModelIds": [], "models": [
        {"id": "flash", "name": "Flash", "capabilities": capabilities()}]}})
}

#[test]
fn picker_and_limit_declaration_read_the_same_catalog() {
    let snapshot = json!({"catalog":{"version":7,"disabledModelIds":["disabled"],"models":[
        {"id":"ready","name":"Ready","zdr":true,"capabilities":capabilities()},
        {"id":"narrow","name":"Narrow","unavailableReason":"limits_undeclared",
            "missingLimits":["maxOutputTokens"],
            "capabilities":dim_agent_types::CatalogCapabilities {
                context_window: Some(128_000), ..Default::default()
            }},
        {"id":"disabled","name":"Disabled","missingLimits":["contextWindow","maxOutputTokens"],
            "capabilities":dim_agent_types::CatalogCapabilities::default()},
        {"id":"blocked","name":"Blocked","unavailableReason":"provider_unavailable",
            "missingLimits":["contextWindow","maxOutputTokens"],
            "capabilities":dim_agent_types::CatalogCapabilities::default()}
    ]}});
    for tui in [true, false] {
        let home = Home::new();
        let mut snapshot = snapshot.clone();
        let daemon = home.daemon(move |wire| {
            wire.hello(&[]);
            if tui {
                let attach = wire.read("session.attach");
                wire.reply(&attach, attach_record(&attach));
                let history = wire.read("session.history");
                wire.reply(
                    &history,
                    json!({"events":[],"through":8,"nextAfter":8,"done":true}),
                );
                wire.no_context();
                let accounts = wire.read("account.providers");
                wire.reply(&accounts, json!([]));
            }
            let catalog = wire.read(if tui {
                "provider.models.query"
            } else {
                "provider.catalog"
            });
            if !tui {
                assert_eq!(catalog["params"], json!({"providerId":"fixture"}));
            }
            wire.reply(
                &catalog,
                if tui {
                    picker_page("fixture", "Fixture", snapshot.clone())
                } else {
                    snapshot.clone()
                },
            );
            if tui {
                wire.hold();
            } else {
                let edit = wire.read("provider.models.edit");
                assert_eq!(
                    edit["params"],
                    json!({"providerId":"fixture","expectedVersion":7,
                    "modelId":"narrow","edit":{"maxOutputTokens":8000},"reply":"summary"})
                );
                wire.reply(&edit, json!({"version":8}));
                snapshot["catalog"]["version"] = json!(8);
                snapshot["catalog"]["models"][1]["missingLimits"] = json!([]);
                snapshot["catalog"]["models"][1]["unavailableReason"] = Value::Null;
                snapshot["catalog"]["models"][1]["capabilities"]["maxOutputTokens"] = json!(8000);
                let catalog = wire.read("provider.catalog");
                wire.reply(&catalog, snapshot);
            }
        });
        if tui {
            let mut terminal = Terminal::resume_tui(home.command());
            terminal.until("test / model");
            terminal.write(b"/models\r");
            terminal.until("Fixture / ready");
            terminal.until("ZDR");
            terminal.until("Fixture: 1 model needs a window");
            home.kill(&terminal);
            terminal.wait();
        } else {
            let output = home
                .command()
                .args([
                    "models",
                    "fixture",
                    "--set-missing-limits",
                    "--context-window",
                    "64000",
                    "--max-output-tokens",
                    "8000",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                "ready\tReady\tavailable\nnarrow\tNarrow\tavailable\ndisabled\tDisabled\tdisabled\nblocked\tBlocked\tunavailable\n"
            );
        }
        daemon.join().unwrap();
    }
}

fn test_provider(models: Value, version: u64) -> Value {
    json!({"providers": [{
        "providerId": "test",
        "displayName": "Test",
        "source": "static",
        "credentialAuthority": "static",
        "version": version,
        "enabled": true,
        "actions": ["models.create", "models.edit", "models.delete", "models.reset",
                    "models.set_enabled", "preferences.update", "refresh"],
        "connection": {"driverKind": "new-api-router"},
        "models": models,
        "preferences": {},
    }]})
}

fn area_models(flash_enabled: bool) -> Value {
    json!([
        model(
            "flash",
            "flash",
            "default",
            flash_enabled,
            &["set_enabled", "edit"]
        ),
        model(
            "tuned",
            "Tuned",
            "override",
            true,
            &["set_enabled", "edit", "reset"]
        ),
        model(
            "custom",
            "Custom",
            "user",
            true,
            &["set_enabled", "edit", "delete"]
        ),
    ])
}

fn area_models_unavailable() -> Value {
    let mut models = area_models(true);
    let mut limited = model("limited", "Limited", "default", true, &["edit"]);
    limited["unavailableReason"] = json!("limits_undeclared");
    models.as_array_mut().unwrap().insert(1, limited);
    models
}

fn area_models_unavailable_after_toggle() -> Value {
    let mut models = area_models_unavailable();
    let tuned = models
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|model| model["model"]["modelId"] == json!("tuned"))
        .unwrap();
    tuned["enabled"] = json!(false);
    models
}

#[test]
fn tui_models_area_opens_and_toggles_a_model() {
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
        let request = wire.read("provider.models.query");
        wire.reply(&request, picker_page("test", "Test", picker_catalog()));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(true), 3));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(true), 3));
        let request = wire.read("provider.models.set_enabled");
        assert_eq!(
            request["params"],
            json!({"providerId": "test", "expectedVersion": 3,
                "modelIds": ["tuned", "custom"]})
        );
        wire.reply(&request, json!({}));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(false), 4));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(false), 4));
        let request = wire.read("provider.models.query");
        wire.reply(&request, picker_page("test", "Test", picker_catalog()));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
    let mut command = home.command();
    sized(&mut command, 100, 32);
    let mut terminal = Terminal::resume_tui(command);
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/models\r");
    terminal.until("Test / flash");
    terminal.until("Manage models");
    terminal.raw(b"\t\r\r");
    terminal.until("Models · Test");
    terminal.until("catalog");
    terminal.until("overrides");
    terminal.until("added");
    terminal.raw(b"\r");
    terminal.until("Disabled flash.");
    terminal.raw(b"\t");
    terminal.until("ID flash");
    terminal.raw(b"\x1b");
    terminal.leave_command_bar();
    terminal.write(b"\x1b[27u");
    terminal.until("Ask anything...");
    home.kill(&terminal);
    terminal.wait();
    daemon.join().unwrap();
}

#[test]
fn tui_models_area_offers_no_toggle_for_an_unavailable_model() {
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
        let request = wire.read("provider.models.query");
        wire.reply(&request, picker_page("test", "Test", picker_catalog()));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models_unavailable(), 3));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models_unavailable(), 3));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models_unavailable(), 3));
        let request = wire.read("provider.models.set_enabled");
        assert_eq!(
            request["params"],
            json!({"providerId": "test", "expectedVersion": 3,
                "modelIds": ["flash", "limited", "custom"]})
        );
        wire.reply(&request, json!({}));
        let request = wire.read("provider.management");
        wire.reply(
            &request,
            test_provider(area_models_unavailable_after_toggle(), 4),
        );
        let request = wire.read("provider.models.query");
        wire.reply(&request, picker_page("test", "Test", picker_catalog()));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/models\r");
    terminal.until("Test / flash");
    terminal.until("Manage models");
    terminal.raw(b"\t\r\r");
    terminal.until("Models · Test");
    terminal.until("unavailable");
    terminal.raw(b"\x1b[B\r");
    terminal.raw(b"\t");
    terminal.until("ID limited");
    terminal.raw(b"\x1b");
    terminal.raw(b"\x1b[B\r");
    terminal.until("Disabled Tuned.");
    terminal.leave_command_bar();
    terminal.write(b"\x1b[27u");
    terminal.until("Ask anything...");
    home.kill(&terminal);
    terminal.wait();
    daemon.join().unwrap();
}

#[test]
fn tui_models_area_keeps_the_panel_on_a_refused_write() {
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
        let request = wire.read("provider.models.query");
        wire.reply(&request, picker_page("test", "Test", picker_catalog()));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(true), 3));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(true), 3));
        let request = wire.read("provider.models.delete");
        assert_eq!(
            request["params"],
            json!({"providerId": "test", "expectedVersion": 3, "modelId": "custom"})
        );
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"Only user models can be deleted",
            "data":{"appError":"provider_unsupported"}}}));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
    let mut terminal = Terminal::resume_tui(home.command());
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/models\r");
    terminal.until("Test / flash");
    terminal.raw(b"\t\r\r");
    terminal.until("Models · Test");
    terminal.raw(b"\x1b[B");
    terminal.until("tuned");
    terminal.raw(b"\x1b[B");
    terminal.until("Custom");
    terminal.raw(b"\x18");
    terminal.until("Custom? Enter confirm");
    terminal.raw(b"\r");
    terminal.until("Only user models can be deleted");
    terminal.raw(b"\x1b[A");
    terminal.until("tuned");
    home.kill(&terminal);
    terminal.wait();
    daemon.join().unwrap();
}

fn area_models_later() -> Value {
    let mut models = area_models(true);
    models[0]["model"]["displayName"] = json!("Flash v4");
    models
}

#[test]
fn tui_models_area_rereads_after_a_conflict() {
    let home = Home::new();
    let script = home.0.join("editor.sh");
    let count = home.0.join("editor-count");
    let captured = home.0.join("edited-document");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             run=$(( $(cat '{count}' 2>/dev/null || echo 0) + 1 ))\n\
             printf '%s' \"$run\" > '{count}'\n\
             cp \"$1\" '{captured}'\n\
             printf '%s' '{{\"displayName\":\"Edited by hand\"}}' > \"$1\"\n",
            count = count.display(),
            captured = captured.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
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
        let request = wire.read("provider.models.query");
        wire.reply(&request, picker_page("test", "Test", picker_catalog()));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(true), 3));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(true), 3));
        let request = wire.read("provider.models.edit");
        assert_eq!(
            request["params"],
            json!({"providerId": "test", "expectedVersion": 3, "modelId": "flash",
                "edit": {"displayName": "Edited by hand"}})
        );
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"Provider version changed; reread before retrying",
            "data":{"appError":"provider_conflict"}}}));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models_later(), 4));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models_later(), 4));
        let request = wire.read("provider.models.edit");
        assert_eq!(
            request["params"],
            json!({"providerId": "test", "expectedVersion": 4, "modelId": "flash",
                "edit": {"displayName": "Edited by hand"}})
        );
        wire.reply(&request, json!({}));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models_later(), 5));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
    let mut command = home.command();
    command.env_remove("VISUAL").env("EDITOR", &script);
    let mut terminal = Terminal::resume_tui(command);
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/models\r");
    terminal.until("Test / flash");
    terminal.raw(b"\t\r\r");
    terminal.until("Models · Test");
    terminal.raw(b"\x05");
    terminal.until("Flash v4");
    terminal.until("The models changed since they were read");
    terminal.until("Your text is kept in");
    terminal.raw(b"\x05");
    terminal.until("Saved Flash v4.");
    home.kill(&terminal);
    terminal.wait();
    daemon.join().unwrap();
    let document = fs::read_to_string(&captured).unwrap();
    assert!(document.contains("\"Flash v4\""), "{document}");
    assert!(!document.contains("Edited by hand"), "{document}");
    let kept: Vec<std::path::PathBuf> = fs::read_dir(home.0.join("edit"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(
        kept.iter().any(|path| fs::read_to_string(path)
            .unwrap_or_default()
            .contains("Edited by hand")),
        "no kept file holds the user's text: {kept:?}"
    );
}

#[test]
fn tui_models_area_reports_a_conflict_whose_reread_fails() {
    let home = Home::new();
    let script = home.0.join("editor.sh");
    let captured = home.0.join("edited-document");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             cp \"$1\" '{captured}'\n\
             printf '%s' '{{\"displayName\":\"Edited by hand\"}}' > \"$1\"\n",
            captured = captured.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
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
        let request = wire.read("provider.models.query");
        wire.reply(&request, picker_page("test", "Test", picker_catalog()));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(true), 3));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models(true), 3));
        let request = wire.read("provider.models.edit");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"Provider version changed; reread before retrying",
            "data":{"appError":"provider_conflict"}}}));
        let request = wire.read("provider.management");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"the provider is unavailable"}}));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models_later(), 4));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models_later(), 4));
        let request = wire.read("provider.models.edit");
        assert_eq!(
            request["params"],
            json!({"providerId": "test", "expectedVersion": 4, "modelId": "flash",
                "edit": {"displayName": "Edited by hand"}})
        );
        wire.reply(&request, json!({}));
        let request = wire.read("provider.management");
        wire.reply(&request, test_provider(area_models_later(), 5));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
    let mut command = home.command();
    command.env_remove("VISUAL").env("EDITOR", &script);
    let mut terminal = Terminal::resume_tui(command);
    terminal.until("test / model");
    shown.send(()).unwrap();
    terminal.write(b"/models\r");
    terminal.until("Test / flash");
    terminal.raw(b"\t\r\r");
    terminal.until("Models · Test");
    terminal.raw(b"\x05");
    terminal.until("The models changed since they were read");
    terminal.until("Your next");
    terminal.until("opens the current document.");
    terminal.until("Your text is kept in");
    terminal.until("the provider is unavailable");
    terminal.raw(b"\x12");
    terminal.until("Flash v4");
    terminal.raw(b"\x05");
    terminal.until("Saved Flash v4.");
    home.kill(&terminal);
    terminal.wait();
    daemon.join().unwrap();
    let document = fs::read_to_string(&captured).unwrap();
    assert!(document.contains("\"Flash v4\""), "{document}");
    assert!(!document.contains("Edited by hand"), "{document}");
    let kept: Vec<std::path::PathBuf> = fs::read_dir(home.0.join("edit"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(
        kept.iter().any(|path| fs::read_to_string(path)
            .unwrap_or_default()
            .contains("Edited by hand")),
        "no kept file holds the user's text: {kept:?}"
    );

    let home = Home::new();
    let path = home.0.join("flash.json");
    let kept = path.display().to_string();
    fs::write(
        &path,
        json!({
            "displayName": "Renamed",
            "contextWindow": 128000,
            "maxOutputTokens": 16384,
            "toolCalling": true,
            "vision": false,
            "reasoning": {"supported": false}
        })
        .to_string(),
    )
    .unwrap();
    let daemon = home.daemon(|wire| {
        hello(wire);
        for _ in 0..2 {
            let request = wire.read("provider.management");
            wire.reply(&request, provider(models(true), 3));
        }
        let request = wire.read("provider.models.edit");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"Provider version changed; reread before retrying",
            "data":{"appError":"provider_conflict"}}}));
        let request = wire.read("provider.management");
        wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32000,
            "message":"the provider is unavailable"}}));
    });
    let output = home
        .command()
        .args(["models", "fixture", "set", "flash", path.to_str().unwrap()])
        .output()
        .unwrap();
    daemon.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("The models changed since they were read; nothing was written."),
        "{stderr}"
    );
    assert!(stderr.contains("the provider is unavailable"), "{stderr}");
    assert!(stderr.contains(&kept), "{stderr}");
}
