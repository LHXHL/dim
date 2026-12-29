use super::web_entry::{frontend_fixture, http, post, web_client};
use super::*;
use dim_app_server::ui::extensions::{
    Directory, ExtensionPageRequest, ExtensionResourceRequest, ExtensionsChanged, PluginRequest,
    PublishFile, RegisterRequest, ResourceError, ResourcePage, ResourcePageRequest,
    ResourceRequest, ResourceStat, UiExtensions, UiResources,
    manifest::{Package, Panel, PanelTitle},
};

fn manifest() -> Value {
    json!({"name":"preview","ui":{"version":1,"root":"ui","panels":[{"id":"viewer","title":{"default":"Preview"},"icon":"icon.svg","entry":"panel.js","placement":"session-panel","requires":["session.state","session.history","session.submit","session.stop","session.context.usage","resources"],"methods":[]}]}})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn content_and_resources_follow_plugin_session_and_publisher_lifetimes() {
    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    config.product_home = None;
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.canonicalize().unwrap()];
    let assets = frontend_fixture();
    config.web_assets = Some(assets.clone());
    let source = home.join("preview");
    std::fs::create_dir_all(source.join("ui")).unwrap();
    std::fs::write(source.join("dim-plugin.json"), manifest().to_string()).unwrap();
    std::fs::write(source.join("ui/panel.js"), "export const revision = 1").unwrap();
    std::fs::write(source.join("ui/lazy.js"), "export const lazy = 1").unwrap();
    std::fs::write(source.join("ui/panel.js.map"), "private source map").unwrap();
    let stale = home.join("ui-cache").join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("abandoned.js"), "old generation").unwrap();
    let v1 = br#"{"version":1,"installed":[],"names":{"unused":{"off":true}}}"#;
    std::fs::write(home.join("plugins.json"), v1).unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    assert!(
        !stale.exists(),
        "abandoned cache generations must be removed at startup"
    );
    let mut local = Client::new_version(&server, false, 4).await;
    let opened = local.rpc("web.open", json!({"port":0})).await["result"].clone();
    let address = opened["address"].as_str().unwrap();
    let bootstrap = opened["url"]
        .as_str()
        .unwrap()
        .split_once("#bootstrap=")
        .unwrap()
        .1;
    let (status, headers, _) = http(
        address,
        post(
            address,
            "/api/auth/exchange",
            &format!("http://{address}"),
            &json!({"token":bootstrap}).to_string(),
        ),
    )
    .await;
    assert_eq!(status, 204);
    let cookie = headers
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let request = |method: &str, path: &str, extra: &str| {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nCookie: {cookie}\r\n{extra}Connection: close\r\n\r\n"
        )
    };
    let mut browser = web_client(address, cookie).await;
    for method in [
        "ui.extensions.list",
        "session.history",
        "session.submit",
        "session.stop",
    ] {
        assert!(
            browser
                .features
                .as_array()
                .unwrap()
                .contains(&json!(method)),
            "missing panel method {method}: {}",
            browser.features
        );
    }
    let installed = local
        .rpc("plugin.install", json!({"source":{"path":source}}))
        .await;
    assert!(installed.get("error").is_none(), "{installed}");
    assert_eq!(
        std::fs::read(home.join("plugins.json.v1.backup")).unwrap(),
        v1
    );
    let record: Value =
        serde_json::from_slice(&std::fs::read(home.join("plugins.json")).unwrap()).unwrap();
    assert_eq!(record["version"], 2);
    assert_eq!(record["names"]["unused"]["off"], true);
    assert_eq!(record["installed"][0]["kinds"], json!(["ui"]));
    let changed = browser.notice("ui.extensions.changed").await;
    let directory = browser.rpc("ui.extensions.list", json!({})).await["result"].clone();
    assert_eq!(changed["params"]["revision"], directory["revision"]);
    assert_eq!(
        directory["extensions"][0]["pluginName"], "preview",
        "{directory}; {installed}"
    );
    assert!(!directory.to_string().contains(home.to_str().unwrap()));
    assert_eq!(directory["errors"], json!([]));
    assert!(
        directory["extensions"][0]["panels"][0]
            .get("icon")
            .is_none(),
        "a missing icon must keep the panel available: {directory}"
    );
    let plain = home.join("plain");
    std::fs::create_dir(&plain).unwrap();
    std::fs::write(plain.join("dim-plugin.json"), r#"{"name":"plain"}"#).unwrap();
    let installed_plain = local
        .rpc("plugin.install", json!({"source":{"path":plain}}))
        .await;
    assert!(installed_plain.get("error").is_none(), "{installed_plain}");
    local.rpc("plugin.reload", json!({"name":"plain"})).await;
    assert_eq!(
        browser.rpc("ui.extensions.list", json!({})).await["result"]["revision"],
        directory["revision"],
        "a package without UI must not invalidate the directory"
    );
    let generation = directory["extensions"][0]["generation"].as_str().unwrap();
    let path = format!("/api/ui/extensions/{generation}/panel.js");
    let (status, headers, body) = http(address, request("GET", &path, "")).await;
    assert_eq!((status, body.as_str()), (200, "export const revision = 1"));
    assert!(headers.contains("text/javascript"));
    assert!(headers.contains("private, no-cache"));
    assert!(headers.contains("nosniff"));
    assert_eq!(
        http(
            address,
            request(
                "GET",
                &path,
                &format!("If-None-Match: \"{generation}\"\r\n")
            )
        )
        .await
        .0,
        304
    );
    let (status, range_headers, partial) =
        http(address, request("GET", &path, "Range: bytes=0-5\r\n")).await;
    assert_eq!((status, partial.as_str()), (206, "export"));
    assert!(range_headers.contains("content-range: bytes 0-5/25"));
    let (status, _, partial) = http(
        address,
        request(
            "GET",
            &path,
            &format!("Range: bytes=0-5\r\nIf-Range: \"{generation}\"\r\n"),
        ),
    )
    .await;
    assert_eq!((status, partial.as_str()), (206, "export"));
    let (status, _, full) = http(
        address,
        request("GET", &path, "Range: bytes=0-5\r\nIf-Range: \"other\"\r\n"),
    )
    .await;
    assert_eq!((status, full.as_str()), (200, "export const revision = 1"));
    let (status, _, empty) = http(address, request("GET", &path, "Range: bytes=99-\r\n")).await;
    assert_eq!((status, empty.as_str()), (416, ""));
    let (status, head_headers, head_body) = http(address, request("HEAD", &path, "")).await;
    assert_eq!(status, 200);
    assert!(head_headers.contains("content-length: 25"));
    assert!(head_body.is_empty());
    assert_eq!(
        http(
            address,
            request("GET", &path, "").replace(&format!("Cookie: {cookie}\r\n"), "")
        )
        .await
        .0,
        401
    );
    assert_eq!(
        http(
            address,
            request("GET", &path, "Origin: http://evil.test\r\n")
        )
        .await
        .0,
        403
    );
    assert_eq!(
        http(
            address,
            request("GET", &path, "Sec-Fetch-Site: cross-site\r\n")
        )
        .await
        .0,
        403
    );
    for suffix in [
        "missing.js",
        "panel.js.map",
        "%2e%2e/dim-plugin.json",
        "%2fetc/passwd",
        "ui%5c..%5csecret",
    ] {
        assert_eq!(
            http(
                address,
                request(
                    "GET",
                    &format!("/api/ui/extensions/{generation}/{suffix}"),
                    ""
                )
            )
            .await
            .0,
            404
        );
    }
    std::fs::write(source.join("ui/lazy.js"), "export const lazy = 2").unwrap();
    assert_eq!(
        http(
            address,
            request(
                "GET",
                &format!("/api/ui/extensions/{generation}/lazy.js"),
                ""
            )
        )
        .await
        .2,
        "export const lazy = 1"
    );
    let icon = source.join("ui/icon.svg");
    std::fs::write(&icon, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
    let reload = local.rpc("plugin.reload", json!({"name":"preview"})).await;
    assert!(reload.get("error").is_none(), "{reload}");
    assert_ne!(reload["result"]["status"], "failed", "{reload}");
    assert_eq!(http(address, request("GET", &path, "")).await.0, 404);
    let next = browser.rpc("ui.extensions.list", json!({})).await["result"].clone();
    assert_ne!(next["extensions"][0]["generation"], generation);
    assert!(next["revision"].as_u64().unwrap() > directory["revision"].as_u64().unwrap());
    assert_eq!(next["extensions"][0]["panels"][0]["icon"], "icon.svg");
    let icon_path = format!(
        "/api/ui/extensions/{}/icon.svg",
        next["extensions"][0]["generation"].as_str().unwrap()
    );
    assert_eq!(http(address, request("GET", &icon_path, "")).await.0, 200);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::metadata(&icon).unwrap().permissions();
        std::fs::set_permissions(&icon, std::fs::Permissions::from_mode(0o000)).unwrap();
        local.rpc("plugin.reload", json!({"name":"preview"})).await;
        std::fs::set_permissions(&icon, permissions).unwrap();
        let unreadable = browser.rpc("ui.extensions.list", json!({})).await["result"].clone();
        assert_eq!(unreadable["errors"], json!([]), "{unreadable}");
        assert_eq!(unreadable["extensions"][0]["pluginName"], "preview");
        assert!(
            unreadable["extensions"][0]["panels"][0]
                .get("icon")
                .is_none()
        );
    }
    let mut renamed = manifest();
    renamed["name"] = json!("renamed");
    std::fs::write(source.join("dim-plugin.json"), renamed.to_string()).unwrap();
    let rejected = local.rpc("plugin.reload", json!({"name":"preview"})).await;
    assert!(rejected.get("error").is_some());
    assert_eq!(
        browser.rpc("ui.extensions.list", json!({})).await["result"]["extensions"],
        json!([])
    );
    std::fs::write(source.join("dim-plugin.json"), manifest().to_string()).unwrap();
    local.rpc("plugin.reload", json!({"name":"preview"})).await;

    let disabled = local
        .rpc("plugin.disable", json!({"name":"UiExtensions"}))
        .await;
    assert!(disabled.get("error").is_none(), "{disabled}");
    assert!(
        browser
            .rpc("ui.extensions.list", json!({}))
            .await
            .get("error")
            .is_some()
    );
    let enabled = local
        .rpc("plugin.enable", json!({"name":"UiExtensions"}))
        .await;
    assert!(enabled.get("error").is_none(), "{enabled}");
    let restored = browser.rpc("ui.extensions.list", json!({})).await;
    assert_eq!(
        restored["result"]["extensions"][0]["pluginName"], "preview",
        "{restored}"
    );
    assert!(restored["result"]["revision"].as_u64().unwrap() > next["revision"].as_u64().unwrap());
    assert_ne!(
        restored["result"]["extensions"][0]["generation"],
        next["extensions"][0]["generation"]
    );

    let created = local.rpc("session.create", json!({"cwd":home})).await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = agent.get_session(id).unwrap();
    let resources = session.session_service::<UiResources>().unwrap();
    let publisher = rutis::Ctx::root().unwrap();
    let stranger = rutis::Ctx::root().unwrap();
    let relative = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: "media.txt".into(),
                media_type: "text/plain".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(relative.code(), "invalid_params");
    let file = home.canonicalize().unwrap().join("media.txt");
    std::fs::write(&file, "0123456789").unwrap();
    let reference = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: file.to_string_lossy().into_owned(),
                media_type: "text/plain".into(),
            },
        )
        .await
        .unwrap();
    let media = format!("/api/ui/sessions/{id}/resources/{}", reference.id);
    for (range, status, expected) in [
        ("bytes=2-5", 206, "2345"),
        ("bytes=-3", 206, "789"),
        ("bytes=7-", 206, "789"),
        ("bytes=20-", 416, ""),
        ("bytes=0-0,2-2", 200, "0123456789"),
        ("items=0-2", 200, "0123456789"),
    ] {
        let (got, headers, body) = http(
            address,
            request("GET", &media, &format!("Range: {range}\r\n")),
        )
        .await;
        assert_eq!(
            (got, body.as_str()),
            (status, expected),
            "{range}: {headers}"
        );
        assert!(headers.contains("private, no-store"));
        if status == 416 {
            assert!(headers.contains("bytes */10"));
        }
    }
    let (status, headers, body) =
        http(address, request("HEAD", &media, "Range: bytes=2-5\r\n")).await;
    assert_eq!(status, 200);
    assert!(headers.contains("content-length: 10"));
    assert!(body.is_empty());
    assert!(
        resources
            .withdraw(&stranger, reference.clone())
            .await
            .is_err()
    );
    let forbidden = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: "/etc/passwd".into(),
                media_type: "text/plain".into(),
            },
        )
        .await;
    assert!(forbidden.is_err());
    let active = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: file.to_string_lossy().into_owned(),
                media_type: "image/svg+xml".into(),
            },
        )
        .await
        .unwrap();
    let active_path = format!("/api/ui/sessions/{id}/resources/{}", active.id);
    let (_, headers, _) = http(address, request("GET", &active_path, "")).await;
    assert!(headers.contains("application/octet-stream"));
    assert!(headers.contains("content-disposition: attachment"));
    resources.withdraw(&publisher, reference).await.unwrap();
    assert_eq!(http(address, request("GET", &media, "")).await.0, 404);
    publisher.shutdown().await.unwrap();
    assert_eq!(http(address, request("GET", &active_path, "")).await.0, 404);

    let large = home.canonicalize().unwrap().join("large.bin");
    std::fs::File::create(&large)
        .unwrap()
        .set_len(64 * 1024 * 1024)
        .unwrap();
    let activity = server.service::<dim_app_server::ProcessActivity>().unwrap();
    let disconnect_ref = resources
        .publish_file(
            &stranger,
            PublishFile {
                path: large.to_str().unwrap().to_owned(),
                media_type: "video/mp4".into(),
            },
        )
        .await
        .unwrap();
    {
        let path = format!("/api/ui/sessions/{id}/resources/{}", disconnect_ref.id);
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket
            .write_all(request("GET", &path, "").as_bytes())
            .await
            .unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.contains("200 OK"), "{line}");
        loop {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            if line == "\r\n" {
                break;
            }
        }
        assert!(
            activity.holds() >= 1,
            "streaming a session resource holds process admission"
        );
        drop(reader);
        tokio::time::timeout(Duration::from_secs(5), async {
            while activity.holds() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("client disconnect cancels streaming and releases SessionUse hold");
    }
    resources.withdraw(&stranger, disconnect_ref).await.unwrap();

    let truncated = home.canonicalize().unwrap().join("truncated.bin");
    std::fs::write(&truncated, vec![b'a'; 128 * 1024]).unwrap();
    let truncated_ref = resources
        .publish_file(
            &stranger,
            PublishFile {
                path: truncated.to_str().unwrap().to_owned(),
                media_type: "application/octet-stream".into(),
            },
        )
        .await
        .unwrap();
    std::fs::write(&truncated, b"short").unwrap();
    let truncated_path = format!("/api/ui/sessions/{id}/resources/{}", truncated_ref.id);
    let (status, _, body) = tokio::time::timeout(
        Duration::from_secs(5),
        http(address, request("GET", &truncated_path, "")),
    )
    .await
    .expect("truncated resource stream terminates cleanly instead of looping");
    assert_eq!(status, 200);
    assert!(body.len() < 128 * 1024, "body len {}", body.len());
    tokio::time::timeout(Duration::from_secs(5), async {
        while activity.holds() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("early-ended stream releases SessionUse hold");
    resources.withdraw(&stranger, truncated_ref).await.unwrap();

    for close_session in [false, true] {
        let published = resources
            .publish_file(
                &stranger,
                PublishFile {
                    path: large.to_string_lossy().into_owned(),
                    media_type: "video/mp4".into(),
                },
            )
            .await
            .unwrap();
        let path = format!("/api/ui/sessions/{id}/resources/{}", published.id);
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket
            .write_all(request("GET", &path, "").as_bytes())
            .await
            .unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.contains("200 OK"));
        loop {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            if line == "\r\n" {
                break;
            }
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            if close_session {
                let closed = local.rpc("session.close", json!({"sessionId":id})).await;
                assert!(closed.get("error").is_none(), "{closed}");
            } else {
                resources.withdraw(&stranger, published).await.unwrap();
            }
        })
        .await
        .expect("withdrawal and closing must finish while the HTTP consumer stops reading");
        drop(reader);
        assert_ne!(http(address, request("GET", &path, "")).await.0, 200);
    }
    stranger.shutdown().await.unwrap();

    let mut unsupported = manifest();
    unsupported["ui"]["version"] = json!(9);
    let mut escaping_icon = manifest();
    escaping_icon["ui"]["panels"][0]["icon"] = json!("../secret.svg");
    let mut missing_entry = manifest();
    missing_entry["ui"]["panels"][0]["entry"] = json!("missing.js");
    let mut bad_placement = manifest();
    bad_placement["ui"]["panels"][0]["placement"] = json!("status-line");
    let mut bad_capability = manifest();
    bad_capability["ui"]["panels"][0]["requires"] = json!(["resources.url"]);
    for invalid in [
        unsupported,
        escaping_icon,
        missing_entry,
        bad_placement,
        bad_capability,
    ] {
        std::fs::write(source.join("dim-plugin.json"), invalid.to_string()).unwrap();
        local.rpc("plugin.reload", json!({"name":"preview"})).await;
        let unavailable = browser.rpc("ui.extensions.list", json!({})).await;
        assert_eq!(unavailable["result"]["extensions"], json!([]));
        assert_eq!(unavailable["result"]["errors"][0]["pluginName"], "preview");
    }
    local.rpc("plugin.disable", json!({"name":"preview"})).await;
    assert_eq!(
        browser.rpc("ui.extensions.list", json!({})).await["result"]["errors"],
        json!([])
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
    std::fs::remove_dir_all(assets).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_typescript_publishes_files_without_binary_bridge_callbacks() {
    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    let home = home.canonicalize().unwrap();
    config.product_home = None;
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.clone()];
    let path = home.join("result.txt");
    std::fs::write(&path, "finite result").unwrap();
    let mut parts = super::session_typescript::fixture();
    parts.rows = vec![
        json!({"id":"ui-resource-fixture","name":parts.anchor.parent().unwrap().join("fixtures/ui-resources.ts"),"provides":{},"config":{"path":path}}),
    ];
    config.session_typescript = Some(parts);
    let server = launch(Arc::new(MockTools), config).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client.rpc("session.create", json!({"cwd":home})).await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let published = super::session_typescript::when_served(
        &mut client,
        "session.preview.publish",
        json!({"sessionId":id}),
    )
    .await;
    assert_eq!(published["result"]["sessionId"], id, "{published}");
    let resource_id = published["result"]["id"].as_str().unwrap().to_owned();
    assert_eq!(published["result"].as_object().unwrap().len(), 2);

    let stat = client
        .rpc(
            "session.preview.stat",
            json!({"sessionId":id,"id":resource_id}),
        )
        .await;
    assert_eq!(
        stat["result"],
        json!({"total": "finite result".len(), "mediaType": "text/plain", "attachment": false}),
        "{stat}"
    );
    let page = client
        .rpc(
            "session.preview.read",
            json!({"sessionId":id,"id":resource_id,"offset":7,"limit":6}),
        )
        .await;
    assert_eq!(page["result"]["offset"], 7, "{page}");
    assert_eq!(page["result"]["bytes"], 6, "{page}");
    assert_eq!(page["result"]["total"], "finite result".len(), "{page}");
    assert_eq!(page["result"]["mediaType"], "text/plain", "{page}");
    assert_eq!(decode(&page["result"]), b"result");

    let routed = client
        .rpc(
            "session.preview.routed",
            json!({"sessionId":id,"id":resource_id}),
        )
        .await;
    assert_eq!(routed["result"]["total"], "finite result".len(), "{routed}");
    assert_eq!(routed["result"]["mediaType"], "text/plain", "{routed}");
    assert_eq!(routed["result"]["attachment"], false, "{routed}");
    assert_eq!(routed["result"]["bytes"], 6, "{routed}");
    assert_eq!(decode(&routed["result"]), b"finite");

    let errors = client
        .rpc(
            "session.preview.errors",
            json!({"sessionId":id,"id":resource_id}),
        )
        .await;
    assert_eq!(
        errors["result"]["missing"],
        json!({"code":"resource_gone","dataCode":"resource_gone"}),
        "{errors}"
    );
    assert_eq!(
        errors["result"]["zeroLimit"],
        json!({"code":"invalid_params","dataCode":"invalid_params"}),
        "{errors}"
    );
    assert_eq!(
        errors["result"]["pastEnd"],
        json!({"code":"invalid_params","dataCode":"invalid_params"}),
        "{errors}"
    );
    assert_eq!(
        errors["result"]["relativePath"],
        json!({"code":"invalid_params","dataCode":"invalid_params"}),
        "{errors}"
    );

    let withdrawn = client
        .rpc(
            "session.preview.withdraw",
            json!({"sessionId":id,"reference":published["result"]}),
        )
        .await;
    assert_eq!(withdrawn["result"], json!({}), "{withdrawn}");
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_record_migration_and_unknown_versions_preserve_original_bytes() {
    let home = super::plugin_manager::home();
    let config = super::plugin_manager::config(&home);
    let record = br#"{"version":1,"installed":[],"names":{}}"#;
    std::fs::write(home.join("plugins.json"), record).unwrap();
    std::fs::write(home.join("plugins.json.v1.backup"), "different record").unwrap();
    let source = home.join("preview");
    std::fs::create_dir_all(source.join("ui")).unwrap();
    std::fs::write(source.join("dim-plugin.json"), manifest().to_string()).unwrap();
    std::fs::write(source.join("ui/panel.js"), "export {}").unwrap();
    let server = launch(Arc::new(MockTools), config.clone()).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let refused = client
        .rpc("plugin.install", json!({"source":{"path":source}}))
        .await;
    assert!(refused.get("error").is_some(), "{refused}");
    assert_eq!(std::fs::read(home.join("plugins.json")).unwrap(), record);
    server.shutdown();
    server.join().await.unwrap();
    let unknown = br#"{"version":900,"installed":[],"names":{}}"#;
    std::fs::write(home.join("plugins.json"), unknown).unwrap();
    assert!(
        try_launch_with(Arc::new(MockTools), config, |_| {})
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(home.join("plugins.json")).unwrap(), unknown);
    std::fs::remove_dir_all(home).unwrap();
}

fn decode(reply: &Value) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(reply["data"].as_str().unwrap())
        .unwrap()
}

async fn wait_listed(client: &mut Client, session: &str, method: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let listed = client
            .rpc("session.methods", json!({"sessionId":session}))
            .await;
        let methods = listed["result"]["methods"].clone();
        if methods
            .as_array()
            .is_some_and(|methods| methods.iter().any(|entry| entry["name"] == method))
        {
            return methods;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{method} is listed: {listed}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_client_reads_snapshot_resources_by_generation() {
    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    config.product_home = None;
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.canonicalize().unwrap()];
    let assets = frontend_fixture();
    config.web_assets = Some(assets.clone());
    let source = home.join("preview");
    std::fs::create_dir_all(source.join("ui")).unwrap();
    std::fs::write(source.join("dim-plugin.json"), manifest().to_string()).unwrap();
    let panel = b"export const revision = 1";
    std::fs::write(source.join("ui/panel.js"), panel).unwrap();
    std::fs::write(source.join("ui/panel.js.map"), "private source map").unwrap();
    std::fs::write(
        home.join("plugins.json"),
        r#"{"version":1,"installed":[],"names":{"unused":{"off":true}}}"#,
    )
    .unwrap();
    let (server, _agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut local = Client::new_version(&server, false, 4).await;
    assert!(
        local
            .features
            .as_array()
            .unwrap()
            .contains(&json!("ui.extensions.read")),
        "a local client must discover the read method"
    );
    let opened = local.rpc("web.open", json!({"port":0})).await["result"].clone();
    let address = opened["address"].as_str().unwrap().to_owned();
    let bootstrap = opened["url"]
        .as_str()
        .unwrap()
        .split_once("#bootstrap=")
        .unwrap()
        .1;
    let (status, headers, _) = http(
        &address,
        post(
            &address,
            "/api/auth/exchange",
            &format!("http://{address}"),
            &json!({"token":bootstrap}).to_string(),
        ),
    )
    .await;
    assert_eq!(status, 204);
    let cookie = headers
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let mut browser = web_client(&address, &cookie).await;
    let installed = local
        .rpc("plugin.install", json!({"source":{"path":source}}))
        .await;
    assert!(installed.get("error").is_none(), "{installed}");
    let directory = local.rpc("ui.extensions.list", json!({})).await["result"].clone();
    let generation = directory["extensions"][0]["generation"]
        .as_str()
        .unwrap()
        .to_owned();

    let first = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":generation,"path":"panel.js","limit":13}),
        )
        .await;
    assert_ok(&first);
    assert_eq!(first["result"]["offset"], 0);
    assert_eq!(first["result"]["bytes"], 13);
    assert_eq!(first["result"]["total"], panel.len());
    assert_eq!(first["result"]["mediaType"], "text/javascript");
    assert_eq!(decode(&first["result"]), &panel[..13]);
    let second = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":generation,"path":"panel.js","offset":13,"limit":13}),
        )
        .await;
    assert_ok(&second);
    assert_eq!(second["result"]["offset"], 13);
    assert_eq!(second["result"]["bytes"], panel.len() - 13);
    assert_eq!(decode(&second["result"]), &panel[13..]);
    assert_eq!(
        second["result"]["offset"].as_u64().unwrap() + second["result"]["bytes"].as_u64().unwrap(),
        second["result"]["total"].as_u64().unwrap(),
        "the last page ends the resource, so no empty read is needed"
    );
    let end = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":generation,"path":"panel.js","offset":panel.len()}),
        )
        .await;
    assert_ok(&end);
    assert_eq!(end["result"]["bytes"], 0);
    assert_eq!(end["result"]["offset"], panel.len());
    assert_eq!(decode(&end["result"]), Vec::<u8>::new());
    let beyond = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":generation,"path":"panel.js","offset":panel.len() + 1}),
        )
        .await;
    assert_eq!(
        beyond["error"]["data"]["appError"], "invalid_params",
        "{beyond}"
    );
    for path in ["missing.js", "panel.js.map"] {
        let reply = local
            .rpc(
                "ui.extensions.read",
                json!({"generation":generation,"path":path}),
            )
            .await;
        assert_eq!(
            reply["error"]["data"]["appError"], "resource_gone",
            "{path}: {reply}"
        );
    }
    for path in ["../x", "/x", ""] {
        let reply = local
            .rpc(
                "ui.extensions.read",
                json!({"generation":generation,"path":path}),
            )
            .await;
        assert_eq!(
            reply["error"]["data"]["appError"], "invalid_params",
            "{path:?}: {reply}"
        );
    }
    let zero = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":generation,"path":"panel.js","limit":0}),
        )
        .await;
    assert_eq!(
        zero["error"]["data"]["appError"], "invalid_params",
        "{zero}"
    );
    let unknown = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":generation,"path":"panel.js","limt":13}),
        )
        .await;
    assert_eq!(
        unknown["error"]["data"]["appError"], "invalid_params",
        "{unknown}"
    );

    let reload = local.rpc("plugin.reload", json!({"name":"preview"})).await;
    assert!(reload.get("error").is_none(), "{reload}");
    let next = local.rpc("ui.extensions.list", json!({})).await["result"].clone();
    let next_generation = next["extensions"][0]["generation"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(next_generation, generation);
    let stale = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":generation,"path":"panel.js","limit":13}),
        )
        .await;
    assert_eq!(
        stale["error"]["data"]["appError"], "resource_gone",
        "{stale}"
    );
    let fresh = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":next_generation,"path":"panel.js","limit":13}),
        )
        .await;
    assert_ok(&fresh);
    assert_eq!(decode(&fresh["result"]), &panel[..13]);

    let denied = browser
        .rpc(
            "ui.extensions.read",
            json!({"generation":next_generation,"path":"panel.js"}),
        )
        .await;
    assert_eq!(
        denied["error"]["data"]["appError"], "unknown_method",
        "{denied}"
    );
    assert!(
        !browser
            .features
            .as_array()
            .unwrap()
            .contains(&json!("ui.extensions.read")),
        "the web entry must not advertise the read method: {}",
        browser.features
    );
    let asset = format!("/api/ui/extensions/{next_generation}/panel.js");
    let (status, _, body) = http(
        &address,
        format!("GET {asset} HTTP/1.1\r\nHost: {address}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert_eq!((status, body.as_str()), (200, "export const revision = 1"));
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
    std::fs::remove_dir_all(assets).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_client_reads_session_resources_with_its_session() {
    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    config.product_home = None;
    let home = home.canonicalize().unwrap();
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.clone()];
    let data: Vec<u8> = Vec::from_fn(300_000, |index| (index % 251) as u8);
    let media = home.join("media.bin");
    std::fs::write(&media, &data).unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut local = Client::new_version(&server, false, 4).await;
    let created = local.rpc("session.create", json!({"cwd":home})).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let methods = wait_listed(&mut local, &id, "session.ui.resources.read").await;
    assert!(
        methods
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "session.ui.resources.read"),
        "{methods}"
    );
    let resources = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(service) = agent
                .get_session(&id)
                .and_then(|session| session.session_service::<UiResources>().ok())
            {
                break service;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "UiResources is provided"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let publisher = rutis::Ctx::root().unwrap();
    let reference = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: media.display().to_string(),
                media_type: "application/octet-stream".into(),
            },
        )
        .await
        .unwrap();
    let page = local
        .rpc(
            "session.ui.resources.read",
            json!({"sessionId":id,"id":reference.id,"offset":100_000,"limit":65_536}),
        )
        .await;
    assert_ok(&page);
    assert_eq!(page["result"]["offset"], 100_000);
    assert_eq!(page["result"]["bytes"], 65_536);
    assert_eq!(page["result"]["total"], 300_000);
    assert_eq!(page["result"]["mediaType"], "application/octet-stream");
    assert_eq!(decode(&page["result"]), &data[100_000..165_536]);
    let past = local
        .rpc(
            "session.ui.resources.read",
            json!({"sessionId":id,"id":reference.id,"offset":300_001}),
        )
        .await;
    assert_eq!(
        past["error"]["data"]["appError"], "invalid_params",
        "{past}"
    );
    let unknown = local
        .rpc(
            "session.ui.resources.read",
            json!({"sessionId":id,"id":reference.id,"ofset":100_000}),
        )
        .await;
    assert_eq!(
        unknown["error"]["data"]["appError"], "invalid_params",
        "{unknown}"
    );

    let active = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: media.display().to_string(),
                media_type: "image/svg+xml".into(),
            },
        )
        .await
        .unwrap();
    let normalized = local
        .rpc(
            "session.ui.resources.read",
            json!({"sessionId":id,"id":active.id,"limit":8}),
        )
        .await;
    assert_ok(&normalized);
    assert_eq!(
        normalized["result"]["mediaType"],
        "application/octet-stream"
    );

    resources
        .withdraw(&publisher, reference.clone())
        .await
        .unwrap();
    let withdrawn = local
        .rpc(
            "session.ui.resources.read",
            json!({"sessionId":id,"id":reference.id}),
        )
        .await;
    assert_eq!(
        withdrawn["error"]["data"]["appError"], "resource_gone",
        "{withdrawn}"
    );

    let other = local.rpc("session.create", json!({"cwd":home})).await;
    assert_ok(&other);
    let other_id = other["result"]["sessionId"].as_str().unwrap().to_owned();
    wait_listed(&mut local, &other_id, "session.ui.resources.read").await;
    let elsewhere = local
        .rpc(
            "session.ui.resources.read",
            json!({"sessionId":other_id,"id":active.id}),
        )
        .await;
    assert_eq!(
        elsewhere["error"]["data"]["appError"], "resource_gone",
        "a resource belongs to its own Session: {elsewhere}"
    );

    let second = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: media.display().to_string(),
                media_type: "application/octet-stream".into(),
            },
        )
        .await
        .unwrap();
    publisher.shutdown().await.unwrap();
    let unloaded = local
        .rpc(
            "session.ui.resources.read",
            json!({"sessionId":id,"id":second.id}),
        )
        .await;
    assert_eq!(
        unloaded["error"]["data"]["appError"], "resource_gone",
        "a publisher's resources end with it: {unloaded}"
    );

    let deleted = local.rpc("session.delete", json!({"sessionId":id})).await;
    assert!(deleted.get("error").is_none(), "{deleted}");
    let closed = local
        .rpc(
            "session.ui.resources.read",
            json!({"sessionId":id,"id":second.id}),
        )
        .await;
    assert_eq!(
        closed["error"]["data"]["appError"], "session_closed",
        "{closed}"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_withdrawal_racing_a_page_read_never_returns_part_of_a_page() {
    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    config.product_home = None;
    let home = home.canonicalize().unwrap();
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.clone()];
    let data: Vec<u8> = (0..(2 * 1024 * 1024u32))
        .map(|index| (index % 251) as u8)
        .collect();
    let media = home.join("large.bin");
    std::fs::write(&media, &data).unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut local = Client::new_version(&server, false, 4).await;
    let created = local.rpc("session.create", json!({"cwd":home})).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    wait_listed(&mut local, &id, "session.ui.resources.read").await;
    let resources = agent
        .get_session(&id)
        .unwrap()
        .session_service::<UiResources>()
        .unwrap();
    let publisher = rutis::Ctx::root().unwrap();
    let reference = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: media.display().to_string(),
                media_type: "application/octet-stream".into(),
            },
        )
        .await
        .unwrap();
    let request = local
        .send(
            "session.ui.resources.read",
            json!({"sessionId":id,"id":reference.id,"limit":1024 * 1024}),
        )
        .await;
    resources
        .withdraw(&publisher, reference.clone())
        .await
        .unwrap();
    let reply = local.response(request).await;
    if reply.get("error").is_some() {
        assert_eq!(
            reply["error"]["data"]["appError"], "resource_gone",
            "{reply}"
        );
    } else {
        assert_eq!(reply["result"]["bytes"], 1024 * 1024, "{reply}");
        assert_eq!(decode(&reply["result"]), &data[..1024 * 1024]);
    }
    publisher.shutdown().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_daemon_restart_ends_old_generations_and_session_resources() {
    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    config.product_home = None;
    let home = home.canonicalize().unwrap();
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.clone()];
    let source = home.join("preview");
    std::fs::create_dir_all(source.join("ui")).unwrap();
    std::fs::write(source.join("dim-plugin.json"), manifest().to_string()).unwrap();
    std::fs::write(source.join("ui/panel.js"), "export const revision = 1").unwrap();
    let asset: Vec<u8> = (0..(1024 * 1024u32))
        .map(|index| (index % 251) as u8)
        .collect();
    std::fs::write(source.join("ui/asset.bin"), &asset).unwrap();
    let media = home.join("media.bin");
    std::fs::write(&media, &asset).unwrap();
    std::fs::write(
        home.join("plugins.json"),
        r#"{"version":1,"installed":[],"names":{"unused":{"off":true}}}"#,
    )
    .unwrap();
    let (generation, session, resource) = {
        let (server, agent) = launch_with_agent(Arc::new(MockTools), config.clone()).await;
        let mut local = Client::new_version(&server, false, 4).await;
        let installed = local
            .rpc("plugin.install", json!({"source":{"path":source}}))
            .await;
        assert!(installed.get("error").is_none(), "{installed}");
        let directory = local.rpc("ui.extensions.list", json!({})).await["result"].clone();
        let generation = directory["extensions"][0]["generation"]
            .as_str()
            .unwrap()
            .to_owned();
        let created = local.rpc("session.create", json!({"cwd":home})).await;
        assert_ok(&created);
        let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
        wait_listed(&mut local, &session, "session.ui.resources.read").await;
        let resources = agent
            .get_session(&session)
            .unwrap()
            .session_service::<UiResources>()
            .unwrap();
        let publisher = rutis::Ctx::root().unwrap();
        let reference = resources
            .publish_file(
                &publisher,
                PublishFile {
                    path: media.display().to_string(),
                    media_type: "application/octet-stream".into(),
                },
            )
            .await
            .unwrap();
        let page = local
            .rpc(
                "ui.extensions.read",
                json!({"generation":generation,"path":"asset.bin","limit":256 * 1024}),
            )
            .await;
        assert_ok(&page);
        assert_eq!(decode(&page["result"]), &asset[..256 * 1024]);
        server.shutdown();
        server.join().await.unwrap();
        drop(agent);
        drop(publisher);
        (generation, session, reference.id)
    };
    let (server, _agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut local = Client::new_version(&server, false, 4).await;
    let stale = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":generation,"path":"asset.bin","limit":256 * 1024}),
        )
        .await;
    assert_eq!(
        stale["error"]["data"]["appError"], "resource_gone",
        "{stale}"
    );
    let directory = local.rpc("ui.extensions.list", json!({})).await["result"].clone();
    let next_generation = directory["extensions"][0]["generation"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(next_generation, generation);
    let fresh = local
        .rpc(
            "ui.extensions.read",
            json!({"generation":next_generation,"path":"asset.bin","limit":256 * 1024}),
        )
        .await;
    assert_ok(&fresh);
    assert_eq!(decode(&fresh["result"]), &asset[..256 * 1024]);
    let old_resource = super::session_typescript::when_served(
        &mut local,
        "session.ui.resources.read",
        json!({"sessionId":session,"id":resource}),
    )
    .await;
    assert_eq!(
        old_resource["error"]["data"]["appError"], "resource_gone",
        "{old_resource}"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_sessions_resource_is_served_to_the_web_entry() {
    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    config.product_home = None;
    let home = home.canonicalize().unwrap();
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.clone()];
    config.web_assets = Some(frontend_fixture());
    let media = home.join("media.txt");
    std::fs::write(&media, "0123456789").unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut v3 = Client::new_version(&server, false, 3).await;
    let created = v3.rpc("session.create", json!({"cwd":home})).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let opened = v3.rpc("web.open", json!({"port":0})).await;
    assert!(opened.get("error").is_none(), "{opened}");
    let opened = opened["result"].clone();
    let address = opened["address"].as_str().unwrap().to_owned();
    let bootstrap = opened["url"]
        .as_str()
        .unwrap()
        .split_once("#bootstrap=")
        .unwrap()
        .1;
    let (status, headers, _) = http(
        &address,
        post(
            &address,
            "/api/auth/exchange",
            &format!("http://{address}"),
            &json!({"token":bootstrap}).to_string(),
        ),
    )
    .await;
    assert_eq!(status, 204);
    let cookie = headers
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let resources = agent
        .get_session(&id)
        .unwrap()
        .session_service::<UiResources>()
        .unwrap();
    let publisher = rutis::Ctx::root().unwrap();
    let reference = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: media.display().to_string(),
                media_type: "text/plain".into(),
            },
        )
        .await
        .unwrap();
    let path = format!("/api/ui/sessions/{id}/resources/{}", reference.id);
    let (status, _, body) = http(
        &address,
        format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!((status, body.as_str()), (200, "0123456789"));
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

struct ProcessCtxCapture(Arc<std::sync::OnceLock<rutis::Ctx>>);

impl rutis::Plugin for ProcessCtxCapture {
    type Deps = ();
    fn name(&self) -> &str {
        "ProcessCtxCapture"
    }
    async fn apply(&self, ctx: &rutis::Ctx, (): ()) -> rutis::Result {
        let _ = self.0.set(ctx.clone());
        Ok(())
    }
}

struct SessionCtxCapture {
    ui: rutis::host::Key<UiResources>,
    captured: Arc<std::sync::OnceLock<(rutis::Ctx, rutis::host::InstanceId)>>,
}

impl rutis::host::DynPlugin for SessionCtxCapture {
    fn name(&self) -> &str {
        "SessionCtxCapture"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.ui.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let instance = self.ui.erase().instance_id().expect("session instance");
            let _ = self.captured.set((ctx.clone(), instance));
            Ok(rutis::host::Effect::Done)
        })
    }
}

fn fixture_panel() -> Panel {
    Panel {
        id: "viewer".into(),
        title: PanelTitle {
            default: "Preview".into(),
            translations: Default::default(),
        },
        icon: None,
        entry: "panel.js".into(),
        placement: "session-panel".into(),
        requires: vec!["resources".into()],
        methods: vec![],
    }
}

async fn call_session_face<T: serde::de::DeserializeOwned>(
    sctx: &rutis::Ctx,
    session_instance: rutis::host::InstanceId,
    service: &str,
    method: &str,
    arg: impl serde::Serialize,
) -> Result<T, rutis_bridge::session::Error> {
    use rutis::host::CtxHost;
    use rutis_bridge::session::{HostDispatch, Value as BridgeValue, host_key_in, settle};

    let dispatch = sctx
        .get_at::<dyn HostDispatch>(&host_key_in(service, session_instance))
        .expect("session service has a HostDispatch");
    let value = dispatch.invoke(
        method,
        BridgeValue::List(vec![BridgeValue::Data(serde_json::to_value(arg).unwrap())]),
    )?;
    let settled = settle(value).await?;
    let json = settled.json()?;
    Ok(serde_json::from_value(json).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_resources_and_ui_extensions_data_faces_match_binding_and_wire_contracts() {
    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    let home = home.canonicalize().unwrap();
    config.product_home = None;
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.clone()];

    let ui_root = home.join("ext-root").join("ui");
    std::fs::create_dir_all(&ui_root).unwrap();
    std::fs::write(ui_root.join("panel.js"), "export const ok = true").unwrap();
    std::fs::write(ui_root.join("blob.bin"), b"0123456789").unwrap();
    std::fs::write(ui_root.join("panel.js.map"), "private source map").unwrap();

    let text_file = home.join("note.txt");
    std::fs::write(&text_file, "hello world").unwrap();
    let svg_file = home.join("icon.svg");
    std::fs::write(&svg_file, "<svg/>").unwrap();

    let process_ctx = Arc::new(std::sync::OnceLock::new());
    let session_ctx = Arc::new(std::sync::OnceLock::new());
    let (server, agent) = launch_with(Arc::new(MockTools), config, {
        let process_ctx = process_ctx.clone();
        let session_ctx = session_ctx.clone();
        move |builder| {
            let process_ctx = process_ctx.clone();
            builder.plugin(move |_| Ok(Box::new(ProcessCtxCapture(process_ctx.clone()))));
            let session_ctx = session_ctx.clone();
            builder.require_feature(
                dim_agent_runtime::Feature::new("SessionCtxCapture").session(
                    "SessionCtxCapture",
                    move |names| {
                        Ok(Box::new(SessionCtxCapture {
                            ui: names.key()?,
                            captured: session_ctx.clone(),
                        }))
                    },
                ),
            );
        }
    })
    .await;

    let pctx = process_ctx.get().unwrap().clone();
    let ui = server.service::<UiExtensions>().unwrap();
    let (observed_tx, mut observed_rx) = tokio::sync::watch::channel(Vec::<(u64, u64)>::new());
    let listener = pctx
        .on::<ExtensionsChanged>({
            let ui = ui.clone();
            move |event, _| {
                let dir_revision = ui.directory().revision;
                observed_tx.send_modify(|events| events.push((event.revision, dir_revision)));
                async { Ok(None) }
            }
        })
        .unwrap();

    let initial_wire: Directory =
        rutis_bridge::session::call_service(&pctx, "uiExtensions", "directory", ())
            .await
            .unwrap();
    assert_eq!(initial_wire, ui.directory());

    rutis_bridge::session::call_service::<()>(
        &pctx,
        "uiExtensions",
        "register",
        (RegisterRequest {
            plugin: "demo".into(),
            name: "Demo".into(),
            package: Some(Package::Supported {
                root: ui_root.to_str().unwrap().to_owned(),
                panels: vec![fixture_panel()],
            }),
        },),
    )
    .await
    .unwrap();

    let wire_plugins: Vec<String> =
        rutis_bridge::session::call_service(&pctx, "uiExtensions", "plugins", ())
            .await
            .unwrap();
    assert_eq!(wire_plugins, ui.plugins());
    assert_eq!(wire_plugins, vec!["demo"]);

    let wire_dir: Directory =
        rutis_bridge::session::call_service(&pctx, "uiExtensions", "directory", ())
            .await
            .unwrap();
    assert_eq!(wire_dir, ui.directory());
    assert_eq!(wire_dir.extensions.len(), 1);
    assert_eq!(wire_dir.extensions[0].plugin_name, "Demo");
    assert!(wire_dir.revision > initial_wire.revision);
    let generation = wire_dir.extensions[0].generation.clone();

    let binding_ext_stat = ui
        .stat(ExtensionResourceRequest {
            generation: generation.clone(),
            path: "panel.js".into(),
        })
        .await
        .unwrap();
    let wire_ext_stat: ResourceStat = rutis_bridge::session::call_service(
        &pctx,
        "uiExtensions",
        "stat",
        (ExtensionResourceRequest {
            generation: generation.clone(),
            path: "panel.js".into(),
        },),
    )
    .await
    .unwrap();
    assert_eq!(wire_ext_stat, binding_ext_stat);
    assert_eq!(
        wire_ext_stat,
        ResourceStat {
            total: 22,
            media_type: "text/javascript".into(),
            attachment: false,
        }
    );

    let bin_stat: ResourceStat = rutis_bridge::session::call_service(
        &pctx,
        "uiExtensions",
        "stat",
        (ExtensionResourceRequest {
            generation: generation.clone(),
            path: "blob.bin".into(),
        },),
    )
    .await
    .unwrap();
    assert_eq!(
        bin_stat,
        ResourceStat {
            total: 10,
            media_type: "application/octet-stream".into(),
            attachment: true,
        }
    );

    let ext_page_req = ExtensionPageRequest {
        generation: generation.clone(),
        path: "panel.js".into(),
        offset: Some(7),
        limit: Some(5),
    };
    let binding_ext_page = ui.read(ext_page_req.clone()).await.unwrap();
    let wire_ext_page: ResourcePage =
        rutis_bridge::session::call_service(&pctx, "uiExtensions", "read", (ext_page_req,))
            .await
            .unwrap();
    assert_eq!(wire_ext_page, binding_ext_page);
    assert_eq!(wire_ext_page.offset, 7);
    assert_eq!(wire_ext_page.bytes, 5);
    assert_eq!(wire_ext_page.total, 22);
    assert_eq!(wire_ext_page.media_type, "text/javascript");
    assert_eq!(
        base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &wire_ext_page.data
        )
        .unwrap(),
        b"const"
    );

    let ext_end_page: ResourcePage = rutis_bridge::session::call_service(
        &pctx,
        "uiExtensions",
        "read",
        (ExtensionPageRequest {
            generation: generation.clone(),
            path: "panel.js".into(),
            offset: Some(22),
            limit: None,
        },),
    )
    .await
    .unwrap();
    assert_eq!(ext_end_page.bytes, 0);

    for bad_req in [
        ExtensionPageRequest {
            generation: generation.clone(),
            path: "../escape.js".into(),
            offset: None,
            limit: None,
        },
        ExtensionPageRequest {
            generation: generation.clone(),
            path: "panel.js".into(),
            offset: Some(0),
            limit: Some(0),
        },
        ExtensionPageRequest {
            generation: generation.clone(),
            path: "panel.js".into(),
            offset: Some(23),
            limit: None,
        },
    ] {
        let err = rutis_bridge::session::call_service::<ResourcePage>(
            &pctx,
            "uiExtensions",
            "read",
            (bad_req,),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), Some("invalid_params"));
    }

    for missing_req in [
        ExtensionPageRequest {
            generation: generation.clone(),
            path: "missing.js".into(),
            offset: None,
            limit: None,
        },
        ExtensionPageRequest {
            generation: generation.clone(),
            path: "panel.js.map".into(),
            offset: None,
            limit: None,
        },
        ExtensionPageRequest {
            generation: "stale-generation".into(),
            path: "panel.js".into(),
            offset: None,
            limit: None,
        },
    ] {
        let err = rutis_bridge::session::call_service::<ResourcePage>(
            &pctx,
            "uiExtensions",
            "read",
            (missing_req,),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), Some("resource_gone"));
    }

    let wire_refusal: Option<String> = rutis_bridge::session::call_service(
        &pctx,
        "uiExtensions",
        "refusal",
        (PluginRequest {
            plugin: "demo".into(),
        },),
    )
    .await
    .unwrap();
    assert_eq!(wire_refusal, None);

    let invalid = rutis_bridge::session::call_service::<()>(
        &pctx,
        "uiExtensions",
        "register",
        (RegisterRequest {
            plugin: "demo".into(),
            name: "Demo".into(),
            package: Some(Package::Supported {
                root: "relative/ui".into(),
                panels: vec![fixture_panel()],
            }),
        },),
    )
    .await
    .unwrap_err();
    assert_eq!(invalid.code(), Some("invalid_params"));

    let empty_panels = rutis_bridge::session::call_service::<()>(
        &pctx,
        "uiExtensions",
        "register",
        (RegisterRequest {
            plugin: "demo".into(),
            name: "Demo".into(),
            package: Some(Package::Supported {
                root: ui_root.to_str().unwrap().to_owned(),
                panels: vec![],
            }),
        },),
    )
    .await
    .unwrap_err();
    assert_eq!(empty_panels.code(), Some("invalid_params"));

    let unsupported = rutis_bridge::session::call_service::<()>(
        &pctx,
        "uiExtensions",
        "register",
        (RegisterRequest {
            plugin: "demo".into(),
            name: "Demo".into(),
            package: Some(Package::Unsupported { version: 9 }),
        },),
    )
    .await
    .unwrap_err();
    assert_eq!(unsupported.code(), Some("unsupported_version"));
    assert_eq!(
        unsupported
            .data()
            .and_then(|value| value["version"].as_u64()),
        Some(9)
    );
    assert!(ui.directory().extensions.is_empty());
    assert_eq!(
        ui.refusal(PluginRequest {
            plugin: "demo".into(),
        })
        .as_deref(),
        Some("Unsupported UI version 9")
    );

    let rejected = rutis_bridge::session::call_service::<()>(
        &pctx,
        "uiExtensions",
        "register",
        (RegisterRequest {
            plugin: "demo".into(),
            name: "Demo".into(),
            package: Some(Package::Rejected {
                message: "bad manifest".into(),
            }),
        },),
    )
    .await
    .unwrap_err();
    assert_eq!(rejected.code(), Some("rejected"));
    assert_eq!(
        ui.refusal(PluginRequest {
            plugin: "demo".into(),
        })
        .as_deref(),
        Some("bad manifest")
    );

    let missing_dir = home.join("missing-ext").join("ui");
    let unavailable = rutis_bridge::session::call_service::<()>(
        &pctx,
        "uiExtensions",
        "register",
        (RegisterRequest {
            plugin: "demo".into(),
            name: "Demo".into(),
            package: Some(Package::Supported {
                root: missing_dir.to_str().unwrap().to_owned(),
                panels: vec![fixture_panel()],
            }),
        },),
    )
    .await
    .unwrap_err();
    assert_eq!(unavailable.code(), Some("resource_unavailable"));

    rutis_bridge::session::call_service::<()>(
        &pctx,
        "uiExtensions",
        "withdraw",
        (PluginRequest {
            plugin: "demo".into(),
        },),
    )
    .await
    .unwrap();
    assert!(ui.plugins().is_empty());
    let final_dir = ui.directory();
    assert!(final_dir.errors.is_empty());

    let waited = tokio::time::timeout(
        Duration::from_secs(5),
        observed_rx.wait_for(|events| {
            events.len() >= 5
                && events
                    .iter()
                    .any(|(emitted, _)| *emitted == final_dir.revision)
        }),
    )
    .await
    .ok()
    .map(|result| result.unwrap().clone());
    let events = waited.unwrap_or_else(|| {
        panic!(
            "each register/refusal/withdraw emits uiExtensions/changed (expected >= 5 events through revision {}): {:?}",
            final_dir.revision,
            *observed_rx.borrow()
        )
    });
    for (emitted, snapshot_rev) in &events {
        assert!(
            *snapshot_rev >= *emitted,
            "directory() read inside listener must see the committed revision"
        );
    }
    let _ = listener.dispose().await;

    let mut local = Client::new_version(&server, false, 4).await;
    let created = local.rpc("session.create", json!({"cwd":home})).await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&session_id).unwrap();
    let resources = session.session_service::<UiResources>().unwrap();
    let (sctx, session_instance) = session_ctx.get().unwrap().clone();
    let publisher = rutis::Ctx::root().unwrap();

    let text_ref = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: text_file.to_str().unwrap().to_owned(),
                media_type: "text/plain".into(),
            },
        )
        .await
        .unwrap();
    let svg_ref = resources
        .publish_file(
            &publisher,
            PublishFile {
                path: svg_file.to_str().unwrap().to_owned(),
                media_type: "image/svg+xml".into(),
            },
        )
        .await
        .unwrap();

    let binding_stat = resources
        .stat(ResourceRequest {
            id: text_ref.id.clone(),
        })
        .unwrap();
    let wire_stat: ResourceStat = call_session_face(
        &sctx,
        session_instance,
        "uiResources",
        "stat",
        ResourceRequest {
            id: text_ref.id.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(wire_stat, binding_stat);
    assert_eq!(
        wire_stat,
        ResourceStat {
            total: 11,
            media_type: "text/plain".into(),
            attachment: false,
        }
    );

    let svg_stat: ResourceStat = call_session_face(
        &sctx,
        session_instance,
        "uiResources",
        "stat",
        ResourceRequest {
            id: svg_ref.id.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        svg_stat,
        ResourceStat {
            total: 6,
            media_type: "application/octet-stream".into(),
            attachment: true,
        }
    );

    let page_req = ResourcePageRequest {
        id: text_ref.id.clone(),
        offset: Some(6),
        limit: Some(5),
    };
    let binding_page = resources.read(page_req.clone()).await.unwrap();
    let wire_page: ResourcePage =
        call_session_face(&sctx, session_instance, "uiResources", "read", page_req)
            .await
            .unwrap();
    assert_eq!(wire_page, binding_page);
    assert_eq!(wire_page.offset, 6);
    assert_eq!(wire_page.bytes, 5);
    assert_eq!(wire_page.total, 11);
    assert_eq!(
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &wire_page.data)
            .unwrap(),
        b"world"
    );

    let bad_limit = call_session_face::<ResourcePage>(
        &sctx,
        session_instance,
        "uiResources",
        "read",
        ResourcePageRequest {
            id: text_ref.id.clone(),
            offset: Some(0),
            limit: Some(0),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(bad_limit.code(), Some("invalid_params"));

    let missing_stat = call_session_face::<ResourceStat>(
        &sctx,
        session_instance,
        "uiResources",
        "stat",
        ResourceRequest {
            id: "unknown-id".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(missing_stat.code(), Some("resource_gone"));

    resources
        .withdraw(&publisher, text_ref.clone())
        .await
        .unwrap();
    let gone_err = resources
        .stat(ResourceRequest { id: text_ref.id })
        .unwrap_err();
    assert!(matches!(gone_err, ResourceError::ResourceGone { .. }));
    assert_eq!(gone_err.code(), "resource_gone");

    publisher.shutdown().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_extensions_refuse_non_utf8_paths_without_lossy_conversion() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    let home = home.canonicalize().unwrap();
    config.product_home = None;
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.clone()];

    let bad_dir = home.join(OsString::from_vec(b"plugin-\xff".to_vec()));
    let bad_ui_dir = bad_dir.join("ui");
    std::fs::create_dir_all(&bad_ui_dir).unwrap();
    std::fs::write(bad_ui_dir.join("panel.js"), "export {}").unwrap();
    let parsed = Package::read(&bad_dir, manifest()["ui"].clone());
    assert!(
        parsed.as_ref().is_err_and(|error| error.contains("UTF-8")),
        "non-UTF-8 UI root must be refused explicitly: {parsed:?}"
    );

    let (server, _agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let ui = server.service::<UiExtensions>().unwrap();
    let asset_root = home.join("bad-asset").join("ui");
    std::fs::create_dir_all(&asset_root).unwrap();
    std::fs::write(asset_root.join("panel.js"), "export {}").unwrap();
    std::fs::write(
        asset_root.join(OsString::from_vec(b"asset-\xff.js".to_vec())),
        "export {}",
    )
    .unwrap();
    let error = ui
        .register(RegisterRequest {
            plugin: "bad-asset".into(),
            name: "Bad Asset".into(),
            package: Some(Package::Supported {
                root: asset_root.to_str().unwrap().to_owned(),
                panels: vec![fixture_panel()],
            }),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            dim_app_server::ui::extensions::UiExtensionsError::ResourceUnavailable { .. }
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("UTF-8"), "{error}");
    assert!(ui.directory().extensions.is_empty());
    assert_eq!(
        ui.refusal(PluginRequest {
            plugin: "bad-asset".into(),
        })
        .as_deref(),
        Some(error.to_string().as_str())
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_typescript_drives_ui_extensions_and_observes_changed_events() {
    let home = super::plugin_manager::home();
    let mut config = super::plugin_manager::config(&home);
    let home = home.canonicalize().unwrap();
    let ui_root = home.join("node-ext").join("ui");
    std::fs::create_dir_all(&ui_root).unwrap();
    std::fs::write(ui_root.join("panel.js"), "export const v = 1").unwrap();

    let mut parts = super::session_typescript::fixture();
    parts.rows = vec![json!({
        "id": "ui-extensions-fixture",
        "name": parts.anchor.parent().unwrap().join("fixtures/ui-extensions.ts"),
        "provides": {},
        "config": {},
    })];
    config.product_home = None;
    config.target_home = Some(home.clone());
    config.file_roots = vec![home.clone()];
    config.session_typescript = Some(parts);

    let server = launch(Arc::new(MockTools), config).await;
    let mut client = Client::new_version(&server, false, 4).await;

    let initial =
        super::process_typescript::files_available(&mut client, "uiprobe.directory", json!({}))
            .await;
    let initial_rev = initial["revision"].as_u64().unwrap();

    let panel = json!({
        "id": "viewer",
        "title": {"default": "Preview"},
        "entry": "panel.js",
        "placement": "session-panel",
        "requires": ["resources"],
        "methods": []
    });
    let registered = client
        .rpc(
            "uiprobe.register",
            json!({
                "plugin": "node-ext",
                "name": "Node Ext",
                "package": {
                    "kind": "supported",
                    "root": ui_root.to_str().unwrap(),
                    "panels": [panel],
                }
            }),
        )
        .await;
    assert_eq!(registered["result"], json!({"ok": true}), "{registered}");

    let plugins = client.rpc("uiprobe.plugins", json!({})).await;
    assert_eq!(
        plugins["result"]["plugins"],
        json!(["node-ext"]),
        "{plugins}"
    );

    let directory = client.rpc("uiprobe.directory", json!({})).await;
    let registered_rev = directory["result"]["revision"].as_u64().unwrap();
    assert!(registered_rev > initial_rev, "{directory}");
    assert_eq!(
        directory["result"]["extensions"][0]["pluginName"],
        "Node Ext"
    );
    let generation = directory["result"]["extensions"][0]["generation"]
        .as_str()
        .unwrap()
        .to_owned();

    let stat = client
        .rpc(
            "uiprobe.stat",
            json!({"generation": generation, "path": "panel.js"}),
        )
        .await;
    assert_eq!(
        stat["result"],
        json!({"ok": true, "total": 18, "mediaType": "text/javascript", "attachment": false}),
        "{stat}"
    );
    let page = client
        .rpc(
            "uiprobe.read",
            json!({"generation": generation, "path": "panel.js", "offset": 7, "limit": 5}),
        )
        .await;
    assert_eq!(page["result"]["ok"], true, "{page}");
    assert_eq!(page["result"]["offset"], 7, "{page}");
    assert_eq!(page["result"]["bytes"], 5, "{page}");
    assert_eq!(page["result"]["total"], 18, "{page}");
    assert_eq!(page["result"]["mediaType"], "text/javascript", "{page}");
    assert_eq!(decode(&page["result"]), b"const");

    let bad_path = client
        .rpc(
            "uiprobe.read",
            json!({"generation": generation, "path": "../escape.js"}),
        )
        .await;
    assert_eq!(
        bad_path["result"],
        json!({"ok": false, "code": "invalid_params", "dataCode": "invalid_params"}),
        "{bad_path}"
    );
    let missing_file = client
        .rpc(
            "uiprobe.read",
            json!({"generation": generation, "path": "missing.js"}),
        )
        .await;
    assert_eq!(
        missing_file["result"],
        json!({"ok": false, "code": "resource_gone", "dataCode": "resource_gone"}),
        "{missing_file}"
    );

    let invalid = client
        .rpc(
            "uiprobe.register",
            json!({
                "plugin": "node-ext",
                "name": "Node Ext",
                "package": {
                    "kind": "supported",
                    "root": "relative/ui",
                    "panels": [panel],
                }
            }),
        )
        .await;
    assert_eq!(invalid["result"]["ok"], false, "{invalid}");
    assert_eq!(invalid["result"]["code"], "invalid_params", "{invalid}");
    assert_eq!(invalid["result"]["dataCode"], "invalid_params", "{invalid}");

    let unsupported = client
        .rpc(
            "uiprobe.register",
            json!({
                "plugin": "node-ext",
                "name": "Node Ext",
                "package": {"kind": "unsupported", "version": 7}
            }),
        )
        .await;
    assert_eq!(unsupported["result"]["ok"], false, "{unsupported}");
    assert_eq!(
        unsupported["result"]["code"], "unsupported_version",
        "{unsupported}"
    );
    assert_eq!(unsupported["result"]["version"], 7, "{unsupported}");

    let refusal = client
        .rpc("uiprobe.refusal", json!({"plugin": "node-ext"}))
        .await;
    assert_eq!(
        refusal["result"]["message"], "Unsupported UI version 7",
        "{refusal}"
    );

    let rejected = client
        .rpc(
            "uiprobe.register",
            json!({
                "plugin": "node-ext",
                "name": "Node Ext",
                "package": {"kind": "rejected", "message": "manifest refused"}
            }),
        )
        .await;
    assert_eq!(rejected["result"]["ok"], false, "{rejected}");
    assert_eq!(rejected["result"]["code"], "rejected", "{rejected}");

    let missing = client
        .rpc(
            "uiprobe.register",
            json!({
                "plugin": "node-ext",
                "name": "Node Ext",
                "package": {
                    "kind": "supported",
                    "root": home.join("missing").join("ui").to_str().unwrap(),
                    "panels": [panel],
                }
            }),
        )
        .await;
    assert_eq!(missing["result"]["ok"], false, "{missing}");
    assert_eq!(
        missing["result"]["code"], "resource_unavailable",
        "{missing}"
    );

    let withdrawn = client
        .rpc("uiprobe.withdraw", json!({"plugin": "node-ext"}))
        .await;
    assert_eq!(withdrawn["result"], json!({}), "{withdrawn}");

    let final_dir = client.rpc("uiprobe.directory", json!({})).await;
    let final_rev = final_dir["result"]["revision"].as_u64().unwrap();
    assert_eq!(final_dir["result"]["extensions"], json!([]));
    assert_eq!(final_dir["result"]["errors"], json!([]));

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let revisions = client.rpc("uiprobe.revisions", json!({})).await;
            let list = revisions["result"]["revisions"].as_array().unwrap();
            if list.contains(&json!(registered_rev)) && list.contains(&json!(final_rev)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Node plugin must observe uiExtensions/changed events");

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn ui_manifest_capabilities_and_placements_follow_strict_contract() {
    let dir = std::env::temp_dir().join(format!("dim-ui-manifest-{}", uuid::Uuid::new_v4()));
    let ui_dir = dir.join("ui");
    std::fs::create_dir_all(&ui_dir).unwrap();
    std::fs::write(
        ui_dir.join("panel.js"),
        "export function mount() { return () => {} }",
    )
    .unwrap();
    let dir = dir.canonicalize().unwrap();

    let accepted = Package::read(
        &dir,
        json!({
            "version": 1,
            "root": "ui",
            "panels": [{
                "id": "meter",
                "title": { "default": "Context Meter" },
                "entry": "panel.js",
                "placement": "session-panel",
                "requires": [
                    "session.state",
                    "session.history",
                    "session.submit",
                    "session.stop",
                    "session.context.usage",
                    "resources"
                ],
                "methods": []
            }]
        }),
    )
    .expect("all documented UI capabilities including session.context.usage must be accepted");
    assert!(
        matches!(accepted, Package::Supported { .. }),
        "{accepted:?}"
    );

    let bad_capability = Package::read(
        &dir,
        json!({
            "version": 1,
            "root": "ui",
            "panels": [{
                "id": "meter",
                "title": { "default": "Context Meter" },
                "entry": "panel.js",
                "placement": "session-panel",
                "requires": ["resources.url"],
                "methods": []
            }]
        }),
    )
    .unwrap_err();
    assert!(
        bad_capability.contains("session.context.usage") && bad_capability.contains("resources"),
        "{bad_capability}"
    );

    let bad_placement = Package::read(
        &dir,
        json!({
            "version": 1,
            "root": "ui",
            "panels": [{
                "id": "meter",
                "title": { "default": "Context Meter" },
                "entry": "panel.js",
                "placement": "status-line",
                "requires": ["session.context.usage"],
                "methods": []
            }]
        }),
    )
    .unwrap_err();
    assert!(bad_placement.contains("session-panel"), "{bad_placement}");

    std::fs::remove_dir_all(&dir).unwrap();
}
