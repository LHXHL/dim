#![cfg(unix)]

use dim_agent_capabilities::defaults;
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_app_server::session_typescript::{PythonConfig, SessionTypeScriptConfig};
use dim_app_server::{ServerConfig, serve};
use dim_import::SessionImport;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Mount the process service only in this disposable host. Both real runtimes must resolve
/// the catalog name and return the Rust service's preview of the same transcript.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE, DIM_TEST_JS_RUNTIME and DIM_TEST_PYTHON"]
async fn typescript_and_python_rows_preview_an_import_by_name() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let transcript = json!({"version": 1, "source": "fixture", "sourceId": "conversation", "cwd": "/fixture", "records": [{"sourceId": "message", "role": "user", "at": 42, "inContext":true, "parts": [{"type":"text","text":"earlier message"}]}]});
    let typescript = home.path().join("ts.json");
    let python = home.path().join("py.json");
    let runtime_path = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_hosts(&mut builder);
    builder
        .catalog_mut()
        .register_shared(dim_import::face::NAME);
    builder.plugin(|_| Ok(Box::new(SessionImport)));
    let server = serve(builder, ServerConfig {
        unix_path: Some(home.path().join("server.sock")),
        product_home: Some(home.path().to_owned()),
        database_path: Some(home.path().join("sessions.sqlite")),
        session_typescript: Some(SessionTypeScriptConfig {
            node: runtime_path("DIM_TEST_NODE"),
            js_runtime: runtime_path("DIM_TEST_JS_RUNTIME"),
            anchor: fixtures.join("../../../../runtime/package.json").canonicalize().unwrap(),
            python: Some(PythonConfig {interpreter: runtime_path("DIM_TEST_PYTHON"), project: fixtures.clone(), packages: None}),
            acquire: None,
            rows: vec![
                json!({"id":"ts-preview", "name":fixtures.join("import_preview.ts"), "provides":{}, "config":{"transcript":transcript, "output":typescript}}),
                json!({"id":"py-preview", "name":"py:import_preview", "provides":{}, "config":{"transcript":transcript, "output":python}}),
            ],
        }),
        ..Default::default()
    }).await.unwrap();
    for path in [typescript, python] {
        let reply = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                if let Ok(bytes) = std::fs::read(&path)
                    && let Ok(reply) = serde_json::from_slice::<Value>(&bytes)
                {
                    break reply;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{}: {:?}",
                path.display(),
                server
                    .diagnostics()
                    .plugins
                    .into_iter()
                    .filter(|row| row.error.is_some() || row.name.contains("preview"))
                    .map(|row| (row.name, row.state, row.error))
                    .collect::<Vec<_>>()
            )
        });
        assert_eq!(reply, json!({"session":transcript,"refusals":[]}));
    }
    server.shutdown();
    server.join().await.unwrap();
}
