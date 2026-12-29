use super::*;
use dim_app_server::{
    plugin_manager::runtime_manager::{Environment, Kind, RuntimeService, Runtimes},
    plugin_manager::session_typescript::SessionTypeScriptConfig,
};
use std::path::{Path, PathBuf};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unavailable_runtime_is_optional_under_acquisition() {
    let home = std::env::temp_dir().join(format!("drm-optional-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, None);
    let rows = vec![json!({
        "id": "typescript",
        "name": "/nonexistent/plugin.js",
        "provides": {},
    })];
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, rows)),
            ..Default::default()
        },
    )
    .await;
    let _client = Client::new_version(&server, false, 3).await;
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

async fn status(client: &mut Client, runtime: usize, status: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let list = client.rpc("runtime.list", json!({})).await;
            assert_ok(&list);
            if list["result"][runtime]["status"] == status {
                return list["result"][runtime].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("runtime {runtime} did not become {status}"))
}

async fn appears(path: &Path) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    while !path.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} did not appear",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn archive_directory(interpreter: &Path) -> PathBuf {
    let directory = interpreter.parent().expect("the interpreter's directory");
    if cfg!(windows) {
        directory.to_owned()
    } else {
        directory
            .parent()
            .expect("the archive directory")
            .to_owned()
    }
}

fn on_path(program: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("a PATH"))
        .map(|directory| directory.join(program))
        .find(|path| path.is_file())
        .expect("the program is on PATH")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_list_reports_a_path_only_while_its_record_matches_the_plan() {
    let home = PathBuf::from("/tmp").join(format!("drm-path-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = home.join("default-plugins.json");
    std::fs::write(
        &defaults,
        r#"{"runtimes": {"node": {"source": "download", "auto": false},
                         "python": {"source": "download", "auto": false}}}"#,
    )
    .unwrap();
    let runtimes = Arc::new(
        Runtimes::load(
            &home,
            &dim_app_server::plugin_manager::Defaults::read(&defaults)
                .unwrap()
                .runtimes,
            None,
        )
        .unwrap(),
    );
    let node = runtimes.plan(Kind::Node).clone();
    std::fs::create_dir_all(node.packages.as_ref().expect("Node packages")).unwrap();
    std::fs::create_dir_all(archive_directory(&node.interpreter)).unwrap();
    let packages = node
        .packages
        .as_ref()
        .expect("Node packages")
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    std::fs::write(
        home.join("runtimes/runtimes.json"),
        json!({"node": {"source": "download", "version": &node.version, "packages": packages}})
            .to_string(),
    )
    .unwrap();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;

    let listed = client.rpc("runtime.list", json!({})).await;
    assert_ok(&listed);
    assert_eq!(
        listed["result"][0]["path"],
        node.interpreter.to_str().unwrap(),
        "the installed runtime reports the interpreter it runs with: {listed}"
    );
    assert!(
        listed["result"][1]["path"].is_null(),
        "a runtime nothing resolved reports no path: {listed}"
    );

    std::fs::write(
        home.join("runtimes/runtimes.json"),
        json!({"node": {"source": "system", "version": node.version, "packages": packages}})
            .to_string(),
    )
    .unwrap();
    let listed = client.rpc("runtime.list", json!({})).await;
    assert_ok(&listed);
    assert_eq!(listed["result"][0]["version"], node.version, "{listed}");
    assert!(
        listed["result"][0]["path"].is_null(),
        "a record that is not this plan's reports no path: {listed}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_list_reports_an_absolute_path_for_a_relative_path_entry() {
    let home = std::env::temp_dir().join(format!("drm-relative-{}", uuid::Uuid::new_v4()));
    let fixture = home.join("system-node");
    let bin = fixture.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let node = bin.join("node");
    std::fs::write(
        &node,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo v22.19.0\nexit 0\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(fixture.join("lib/node_modules/npm/bin")).unwrap();
    std::fs::write(fixture.join("lib/node_modules/npm/bin/npm-cli.js"), "").unwrap();

    let cwd = std::env::current_dir().unwrap();
    let absolute = bin.canonicalize().unwrap();
    let ups = cwd
        .components()
        .filter(|component| matches!(component, std::path::Component::Normal(_)))
        .count();
    let relative = PathBuf::from("../".repeat(ups)).join(absolute.strip_prefix("/").unwrap());
    assert!(
        !relative.is_absolute(),
        "the entry is relative: {relative:?}"
    );

    let defaults = home.join("default-plugins.json");
    std::fs::write(
        &defaults,
        r#"{"runtimes": {"node": {"source": "system", "auto": false},
                         "python": {"source": "download", "auto": false}}}"#,
    )
    .unwrap();
    let runtimes = Arc::new(
        Runtimes::load(
            &home,
            &dim_app_server::plugin_manager::Defaults::read(&defaults)
                .unwrap()
                .runtimes,
            Some(environment(relative.into_os_string())),
        )
        .unwrap(),
    );
    std::fs::create_dir_all(
        runtimes
            .plan(Kind::Node)
            .packages
            .as_ref()
            .expect("Node packages"),
    )
    .unwrap();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let install = client.rpc("runtime.install", json!({"name": "node"})).await;
    assert_ok(&install);

    let entry = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let list = client.rpc("runtime.list", json!({})).await;
            assert_ok(&list);
            if list["result"][0]["path"].is_string() {
                return list["result"][0].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("runtime.list reported no path");

    let path = entry["path"].as_str().unwrap();
    assert!(
        Path::new(path).is_absolute(),
        "the reported interpreter path is absolute: {entry}"
    );
    assert_eq!(
        Path::new(path).canonicalize().unwrap(),
        node.canonicalize().unwrap(),
        "the reported path names the fixture: {entry}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

struct FixtureUv {
    directory: PathBuf,
    fallbacks: Vec<PathBuf>,
}

impl FixtureUv {
    fn new(version: &str) -> Self {
        Self::with_fallback(version, None)
    }

    fn with_fallback(version: &str, fallback: Option<&str>) -> Self {
        let directory = Self::fixture(version);
        let fallbacks: Vec<PathBuf> = fallback.into_iter().map(Self::fixture).collect();
        Self {
            directory,
            fallbacks,
        }
    }

    fn search_path(&self) -> std::ffi::OsString {
        std::env::join_paths(std::iter::once(&self.directory).chain(&self.fallbacks)).unwrap()
    }

    fn fixture(version: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!("dm-uv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        write_script(&directory, "uv", &format!("echo \"uv {version}\""));
        write_script(&directory, "uvx", "exit 0");
        directory
    }

    fn restore_uv(&self, version: &str) {
        write_script(&self.directory, "uv", &format!("echo \"uv {version}\""));
    }
}

fn write_script(directory: &Path, name: &str, body: &str) {
    let file = directory.join(name);
    std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Drop for FixtureUv {
    fn drop(&mut self) {
        for directory in std::iter::once(&self.directory).chain(&self.fallbacks) {
            let _ = std::fs::remove_dir_all(directory);
        }
    }
}

fn write_defaults(home: &Path, runtimes: &str) -> PathBuf {
    let path = home.join("default-plugins.json");
    std::fs::write(&path, format!(r#"{{"runtimes": {runtimes}}}"#)).unwrap();
    path
}

fn environment(path: std::ffi::OsString) -> Environment {
    Environment {
        path,
        ..Default::default()
    }
}

fn load_runtimes(home: &Path, defaults: &Path, environment: Option<Environment>) -> Arc<Runtimes> {
    Arc::new(
        Runtimes::load(
            home,
            &dim_app_server::plugin_manager::Defaults::read(defaults)
                .unwrap()
                .runtimes,
            environment,
        )
        .unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_defaults_detect_each_system_interpreter_without_acquiring_it() {
    let defaults = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/default-plugins.json");
    for available in [0, 1, 2, 4, 7] {
        let home = tempfile::tempdir().unwrap();
        let search = home.path().join("bin");
        std::fs::create_dir(&search).unwrap();
        for (index, program) in ["node", "python3", "uv"].into_iter().enumerate() {
            if available & (1 << index) != 0 {
                write_script(&search, program, "exit 1");
            } else if available != 0 {
                std::fs::write(search.join(program), "not executable").unwrap();
            }
        }
        let runtimes = load_runtimes(
            home.path(),
            &defaults,
            Some(environment(search.into_os_string())),
        );
        let server = serve(home.path(), runtimes).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let listed = client.rpc("runtime.list", json!({})).await;
        assert_ok(&listed);
        assert_eq!(listed["result"].as_array().unwrap().len(), 3, "{listed}");
        for (index, entry) in listed["result"].as_array().unwrap().iter().enumerate() {
            let source = if available & (1 << index) != 0 {
                "system"
            } else {
                "download"
            };
            assert_eq!(entry["source"], source, "{listed}");
            assert_eq!(entry["auto"], false, "{listed}");
            assert_eq!(entry["status"], "off", "{listed}");
            assert!(entry["path"].is_null(), "{listed}");
        }
        assert!(!home.path().join("runtimes/config.json").exists());
        assert!(!home.path().join("runtimes/runtimes.json").exists());
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_defaults_keep_installed_downloads_at_startup() {
    let home = tempfile::tempdir().unwrap();
    let search = home.path().join("bin");
    std::fs::create_dir(&search).unwrap();
    let path_node_started = home.path().join("path-node-started");
    write_script(
        &search,
        "node",
        &format!("echo yes > {:?}; echo v18.0.0", path_node_started),
    );
    write_script(&search, "python3", "echo 3.10.0");
    write_script(&search, "uv", "echo uv 0.10.0");

    let previous_defaults = write_defaults(
        home.path(),
        r#"{"node": {"source":"download"}, "python": {"source":"download"}, "uv": {"source":"download"}}"#,
    );
    let previous = load_runtimes(home.path(), &previous_defaults, None);
    let node = previous.plan(Kind::Node);
    let python = previous.plan(Kind::Python);
    let uv = previous.plan(Kind::Uv);
    let node_bin = node.interpreter.parent().unwrap();
    std::fs::create_dir_all(node_bin).unwrap();
    write_script(node_bin, "node", "exit 42");
    let node_packages = node.packages.as_ref().unwrap();
    std::fs::create_dir_all(previous.js_runtime()).unwrap();
    let uv_bin = uv.interpreter.parent().unwrap();
    std::fs::create_dir_all(uv_bin).unwrap();
    write_script(uv_bin, "uv", "exit 0");
    let record_file = home.path().join("runtimes/runtimes.json");
    let records = json!({
        "node": {"source":"download", "version":node.version, "packages":node_packages.file_name().unwrap().to_str().unwrap()},
        "python": {"source":"system", "version":"3.12.0", "packages":python.packages.as_ref().unwrap().file_name().unwrap().to_str().unwrap()},
        "uv": {"source":"download", "version":uv.version},
    })
    .to_string();
    std::fs::write(&record_file, &records).unwrap();

    let defaults = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/default-plugins.json");
    let runtimes = load_runtimes(
        home.path(),
        &defaults,
        Some(environment(search.into_os_string())),
    );
    let server = serve(home.path(), runtimes).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let listed = client.rpc("runtime.list", json!({})).await;
    assert_ok(&listed);
    assert_eq!(listed["result"][0]["source"], "download", "{listed}");
    let launched = status(&mut client, 0, "down").await;
    assert_eq!(launched["auto"], false, "{launched}");
    assert_eq!(
        launched["path"],
        node.interpreter.to_str().unwrap(),
        "{launched}"
    );
    assert!(
        launched["reason"].as_str().unwrap().contains("42"),
        "{launched}"
    );
    assert!(!path_node_started.exists());
    let failed = status(&mut client, 1, "failed").await;
    assert_eq!(failed["source"], "system", "{failed}");
    assert!(
        failed["reason"].as_str().unwrap().contains("3.10.0"),
        "{failed}"
    );
    let installed = status(&mut client, 2, "ready").await;
    assert_eq!(installed["source"], "download", "{installed}");
    assert_eq!(
        installed["path"],
        uv.interpreter.to_str().unwrap(),
        "{installed}"
    );
    assert!(!home.path().join("runtimes/config.json").exists());
    assert_eq!(std::fs::read_to_string(record_file).unwrap(), records);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_defaults_reacquire_downloads_when_pins_change() {
    use std::process::Stdio;

    let defaults = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/default-plugins.json");
    for (version_changed, packages_changed) in [(true, false), (false, true)] {
        let home = tempfile::tempdir().unwrap();
        let search = home.path().join("bin");
        std::fs::create_dir(&search).unwrap();
        let path_node_started = home.path().join("path-node-started");
        write_script(
            &search,
            "node",
            &format!("echo yes > {:?}; echo v18.0.0", path_node_started),
        );
        let prior = write_defaults(home.path(), r#"{"node": {"source": "download"}}"#);
        let prior = load_runtimes(
            home.path(),
            &prior,
            Some(environment(search.clone().into_os_string())),
        );
        let plan = prior.plan(Kind::Node);
        let recorded_version = if version_changed {
            "24.20.0"
        } else {
            &plan.version
        };
        assert!(!version_changed || recorded_version != plan.version);
        let archive = archive_directory(&plan.interpreter);
        let recorded_archive = archive.with_file_name(
            archive
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .replace(&plan.version, recorded_version),
        );
        let packages = plan.packages.as_ref().unwrap();
        let recorded_packages = if packages_changed {
            packages.with_file_name("node-packages-1111111111111111")
        } else {
            packages.clone()
        };
        let recorded_bin = recorded_archive.join("bin");
        std::fs::create_dir_all(&recorded_bin).unwrap();
        write_script(&recorded_bin, "node", "exit 42");
        std::fs::create_dir_all(&recorded_packages).unwrap();
        let record_file = home.path().join("runtimes/runtimes.json");
        let record = json!({"node": {
            "source":"download", "version":recorded_version,
            "packages":recorded_packages.file_name().unwrap().to_str().unwrap(),
        }})
        .to_string();
        std::fs::write(&record_file, &record).unwrap();

        let socket = home.path().join("ipc/server.sock");
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
            .args(["--mock-model", "--no-ws", "--unix"])
            .arg(&socket)
            .arg("--home")
            .arg(home.path())
            .arg("--defaults")
            .arg(&defaults)
            .env_clear()
            .env("PATH", &search)
            .env("HOME", home.path())
            .env("DIMCODE_HOME", home.path())
            .env("HTTPS_PROXY", "http://127.0.0.1:0")
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(
            Duration::from_secs(10),
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(line.contains("unixPath"), "{line}");
        let mut client = Client {
            transport: Transport::Unix(BufReader::new(UnixStream::connect(&socket).await.unwrap())),
            id: 0,
            notices: vec![],
            instance: Value::Null,
            features: Value::Null,
        };
        assert_ok(
            &client
                .rpc("hello", json!({"protocolVersion": 3, "clientKind":"other"}))
                .await,
        );
        let listed = client.rpc("runtime.list", json!({})).await;
        assert_ok(&listed);
        assert_eq!(listed["result"][0]["source"], "download", "{listed}");
        let failed = status(&mut client, 0, "failed").await;
        assert_eq!(failed["auto"], false, "{failed}");
        assert!(
            failed["reason"]
                .as_str()
                .unwrap()
                .contains("SHASUMS256.txt"),
            "{failed}"
        );
        assert!(!path_node_started.exists());
        assert!(recorded_bin.join("node").is_file());
        assert!(recorded_packages.is_dir());
        assert_eq!(std::fs::read_to_string(record_file).unwrap(), record);
        assert!(!home.path().join("runtimes/config.json").exists());
        child.kill().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_defaults_preserve_explicit_user_and_preset_choices() {
    for available in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let search = home.path().join("bin");
        std::fs::create_dir(&search).unwrap();
        if available {
            for program in ["node", "python3", "uv"] {
                write_script(&search, program, "exit 1");
            }
        }
        let defaults = write_defaults(
            home.path(),
            r#"{"node": {"source": "system", "auto": true},
                "python": {"source": "download", "auto": false},
                "uv": {"source": "system", "auto": false}}"#,
        );
        let config = r#"{"node":{"source":"download","auto":false},"python":{"source":"system"}}"#;
        std::fs::create_dir(home.path().join("runtimes")).unwrap();
        std::fs::write(home.path().join("runtimes/config.json"), config).unwrap();
        let runtimes = load_runtimes(
            home.path(),
            &defaults,
            Some(environment(search.into_os_string())),
        );
        let server = serve(home.path(), runtimes).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let listed = client.rpc("runtime.list", json!({})).await;
        assert_ok(&listed);
        for (index, source) in ["download", "system", "system"].into_iter().enumerate() {
            let entry = &listed["result"][index];
            assert_eq!(entry["source"], source, "{listed}");
            assert_eq!(entry["auto"], false, "{listed}");
            assert_eq!(entry["status"], "off", "{listed}");
        }
        assert_eq!(
            std::fs::read_to_string(home.path().join("runtimes/config.json")).unwrap(),
            config
        );
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_defaults_report_how_to_recover_from_system_acquisition_failures() {
    let explicit_home = tempfile::tempdir().unwrap();
    let explicit_search = explicit_home.path().join("bin");
    std::fs::create_dir(&explicit_search).unwrap();
    write_script(&explicit_search, "node", "echo v16.18.0");
    write_script(&explicit_search, "python3", "echo 3.10.0");
    write_script(&explicit_search, "uv", "echo uv 0.13.7");
    let explicit_defaults = write_defaults(
        explicit_home.path(),
        r#"{"node": {"source": "system", "auto": false},
            "python": {"source": "system", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );
    let runtimes = load_runtimes(
        explicit_home.path(),
        &explicit_defaults,
        Some(environment(explicit_search.clone().into_os_string())),
    );
    let server = serve(explicit_home.path(), runtimes).await;
    let mut client = Client::new_version(&server, false, 3).await;
    for (index, name, diagnostic) in [
        (0, "node", "16.18.0, 22.19 or later is required"),
        (1, "python", "3.10.0, 3.12 or later is required"),
        (2, "uv", "has no uvx at"),
    ] {
        let install = client.rpc("runtime.install", json!({"name": name})).await;
        assert_ok(&install);
        let failed = status(&mut client, index, "failed").await;
        assert_eq!(failed["source"], "system", "{failed}");
        let reason = failed["reason"].as_str().unwrap();
        assert!(reason.contains(diagnostic), "{failed}");
        assert!(
            reason.contains(&format!("dimcode runtime config {name} --source download")),
            "{failed}"
        );
        assert!(
            !reason.contains("managed download failed"),
            "explicit system source must not fall back to download: {failed}"
        );
    }
    write_script(&explicit_search, "node", "echo v24.0.0");
    assert_ok(&client.rpc("runtime.install", json!({"name": "node"})).await);
    let failed = status(&mut client, 0, "failed").await;
    assert_eq!(failed["source"], "system", "{failed}");
    let reason = failed["reason"].as_str().unwrap();
    assert!(reason.contains("has no bundled npm at"), "{failed}");
    assert!(
        reason.contains("dimcode runtime config node --source download"),
        "{failed}"
    );
    assert!(!explicit_home.path().join("runtimes/config.json").exists());
    assert!(!explicit_home.path().join("runtimes/runtimes.json").exists());
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let defaults = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/default-plugins.json");
    let home = tempfile::tempdir().unwrap();
    let search = home.path().join("bin");
    std::fs::create_dir(&search).unwrap();
    write_script(
        &search,
        "python3",
        "if [ \"$1\" = -c ]; then echo 3.12.0; else echo 'No module named pip' >&2; exit 1; fi",
    );
    let runtimes = load_runtimes(
        home.path(),
        &defaults,
        Some(environment(search.into_os_string())),
    );
    let server = serve(home.path(), runtimes).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let install = client
        .rpc("runtime.install", json!({"name": "python"}))
        .await;
    assert_ok(&install);
    let failed = status(&mut client, 1, "failed").await;
    assert_eq!(failed["source"], "system", "{failed}");
    let reason = failed["reason"].as_str().unwrap();
    assert!(reason.contains("No module named pip"), "{failed}");
    assert!(
        reason.contains("dimcode runtime config python --source download"),
        "{failed}"
    );
    assert!(!home.path().join("runtimes/config.json").exists());
    assert!(!home.path().join("runtimes/runtimes.json").exists());
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_defaults_fall_back_to_download_when_unset_system_interpreter_is_incompatible() {
    use std::process::Stdio;

    let defaults = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/default-plugins.json");
    let home = tempfile::tempdir().unwrap();
    let search = home.path().join("bin");
    std::fs::create_dir(&search).unwrap();
    let node_checked = home.path().join("node-checked");
    write_script(
        &search,
        "node",
        &format!("echo checked > {:?}; echo v16.18.0", node_checked),
    );
    write_script(&search, "python3", "echo 3.10.0");
    write_script(&search, "uv", "echo uv 0.13.7");

    let socket = home.path().join("ipc/server.sock");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args(["--mock-model", "--no-ws", "--unix"])
        .arg(&socket)
        .arg("--home")
        .arg(home.path())
        .arg("--defaults")
        .arg(&defaults)
        .env_clear()
        .env("PATH", &search)
        .env("HOME", home.path())
        .env("DIMCODE_HOME", home.path())
        .env("HTTPS_PROXY", "http://127.0.0.1:0")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut line = String::new();
    tokio::time::timeout(
        Duration::from_secs(10),
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(line.contains("unixPath"), "{line}");
    let mut client = Client {
        transport: Transport::Unix(BufReader::new(UnixStream::connect(&socket).await.unwrap())),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    assert_ok(
        &client
            .rpc(
                "hello",
                json!({"protocolVersion": 3, "clientKind": "other"}),
            )
            .await,
    );

    let listed = client.rpc("runtime.list", json!({})).await;
    assert_ok(&listed);
    for index in 0..3 {
        assert_eq!(listed["result"][index]["source"], "system", "{listed}");
        assert_eq!(listed["result"][index]["status"], "off", "{listed}");
    }
    let probe = client.rpc("compat_marketplace.list", json!({})).await;
    assert_eq!(
        probe["error"]["data"]["appError"], "unknown_method",
        "passive compat read must not bootstrap Node: {probe}"
    );
    assert!(
        !node_checked.exists(),
        "passive reads must not run or download runtimes"
    );

    for (index, name, system_diagnostic, checksum_marker) in [
        (
            0,
            "node",
            "16.18.0, 22.19 or later is required",
            "SHASUMS256.txt",
        ),
        (
            1,
            "python",
            "3.10.0, 3.12 or later is required",
            "SHA256SUMS",
        ),
        (2, "uv", "has no uvx at", "sha256.sum"),
    ] {
        assert_ok(&client.rpc("runtime.install", json!({"name": name})).await);
        let failed = status(&mut client, index, "failed").await;
        assert_eq!(
            failed["source"], "download",
            "unset source must fall back to managed download: {failed}"
        );
        let reason = failed["reason"].as_str().unwrap();
        assert!(reason.contains(system_diagnostic), "{failed}");
        assert!(reason.contains("managed download failed:"), "{failed}");
        assert!(reason.contains(checksum_marker), "{failed}");
    }
    assert!(node_checked.exists());
    assert!(!home.path().join("runtimes/config.json").exists());
    assert!(!home.path().join("runtimes/runtimes.json").exists());

    let explicit = client
        .rpc(
            "runtime.configure",
            json!({"name": "node", "source": "system"}),
        )
        .await;
    assert_ok(&explicit);
    let failed = status(&mut client, 0, "failed").await;
    assert_eq!(failed["source"], "system", "{failed}");
    let reason = failed["reason"].as_str().unwrap();
    assert!(
        reason.contains("16.18.0, 22.19 or later is required"),
        "{failed}"
    );
    assert!(
        reason.contains("dimcode runtime config node --source download"),
        "{failed}"
    );
    assert!(
        !reason.contains("managed download failed"),
        "explicit system source must not fall back: {failed}"
    );

    child.kill().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_list_shows_the_uv_tool_off() {
    let home = std::env::temp_dir().join(format!("drm-uv-off-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "download", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, None);
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let listed = client.rpc("runtime.list", json!({})).await;
    assert_ok(&listed);
    assert_eq!(listed["result"].as_array().unwrap().len(), 3, "{listed}");
    let uv = &listed["result"][2];
    assert_eq!(uv["name"], "uv", "{listed}");
    assert_eq!(uv["source"], "download", "{listed}");
    assert_eq!(uv["version"], "0.13.7", "{listed}");
    assert_eq!(uv["status"], "off", "{listed}");
    assert!(uv["path"].is_null(), "{listed}");
    assert_eq!(listed["result"][0]["status"], "off", "{listed}");
    assert_eq!(listed["result"][1]["status"], "off", "{listed}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_system_uv_fixture_reads_ready_with_its_own_path() {
    let fixture = FixtureUv::new("0.13.7");
    let home = std::env::temp_dir().join(format!("drm-uv-system-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(fixture.search_path())));
    assert_eq!(
        runtimes.plan(Kind::Uv).interpreter,
        fixture.directory.join("uv"),
        "a system uv is the fixture the PATH names"
    );
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let before = client.rpc("runtime.list", json!({})).await;
    assert_ok(&before);
    assert_eq!(before["result"][2]["status"], "off", "{before}");

    let install = client.rpc("runtime.install", json!({"name": "uv"})).await;
    assert_ok(&install);
    let ready = status(&mut client, 2, "ready").await;
    assert_eq!(ready["source"], "system", "{ready}");
    assert_eq!(ready["version"], "0.13.7", "{ready}");
    assert_eq!(
        ready["path"],
        fixture.directory.join("uv").to_str().unwrap(),
        "the checked fixture is the path: {ready}"
    );
    let records: Value =
        serde_json::from_slice(&std::fs::read(home.join("runtimes/runtimes.json")).unwrap())
            .unwrap();
    assert_eq!(records["uv"]["source"], "system", "{records}");
    assert_eq!(records["uv"]["version"], "0.13.7", "{records}");
    assert!(
        records["uv"].get("packages").is_none(),
        "a tool has no packages: {records}"
    );
    let after = client.rpc("runtime.list", json!({})).await;
    assert_ok(&after);
    assert_eq!(
        after["result"][0], before["result"][0],
        "installing uv leaves node alone: {after}"
    );
    assert_eq!(
        after["result"][1], before["result"][1],
        "installing uv leaves python alone: {after}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_system_uv_reads_off_and_installs_again() {
    let fixture = FixtureUv::with_fallback("0.13.7", Some("0.10.9"));
    let home = std::env::temp_dir().join(format!("drm-uv-removed-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(fixture.search_path())));
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    status(&mut client, 2, "ready").await;

    std::fs::remove_file(fixture.directory.join("uv")).unwrap();
    let off = client.rpc("runtime.list", json!({})).await;
    assert_ok(&off);
    assert_eq!(off["result"][2]["status"], "off", "{off}");
    assert!(
        off["result"][2]["path"].is_null(),
        "an installed tool whose executable is gone reports no path: {off}"
    );

    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    let failed = status(&mut client, 2, "failed").await;
    let reason = failed["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("0.10.9"), "{failed}");
    assert!(reason.contains("0.11"), "{failed}");

    fixture.restore_uv("0.13.7");
    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    let ready = status(&mut client, 2, "ready").await;
    assert_eq!(ready["version"], "0.13.7", "{ready}");
    assert_eq!(
        ready["path"],
        fixture.directory.join("uv").to_str().unwrap(),
        "{ready}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn configuring_uv_writes_the_merged_file_and_applies_it() {
    let fixture = FixtureUv::new("0.13.7");
    let home = std::env::temp_dir().join(format!("drm-uv-configure-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "download", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(fixture.search_path())));
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let configured = client
        .rpc(
            "runtime.configure",
            json!({"name": "uv", "source": "system"}),
        )
        .await;
    assert_ok(&configured);
    assert_eq!(configured["result"]["source"], "system", "{configured}");
    let ready = status(&mut client, 2, "ready").await;
    assert_eq!(
        ready["path"],
        fixture.directory.join("uv").to_str().unwrap(),
        "{ready}"
    );
    let file: Value =
        serde_json::from_slice(&std::fs::read(home.join("runtimes/config.json")).unwrap()).unwrap();
    assert_eq!(file["uv"]["source"], "system", "{file}");
    assert!(
        file["uv"]["auto"].is_null(),
        "the merge keeps the fields it was not given unset: {file}"
    );

    let configured = client
        .rpc("runtime.configure", json!({"name": "uv", "auto": true}))
        .await;
    assert_ok(&configured);
    assert_eq!(configured["result"]["auto"], true, "{configured}");
    assert_eq!(configured["result"]["status"], "ready", "{configured}");
    let file: Value =
        serde_json::from_slice(&std::fs::read(home.join("runtimes/config.json")).unwrap()).unwrap();
    assert_eq!(file["uv"]["source"], "system", "{file}");
    assert_eq!(file["uv"]["auto"], true, "{file}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "downloads the uv archive"]
async fn uv_runtime_manager_downloads_the_pinned_tool() {
    let home = std::env::temp_dir().join(format!("drm-uv-download-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "system", "auto": false},
            "python": {"source": "system", "auto": false},
            "uv": {"source": "download", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, None);
    let uv = runtimes.plan(Kind::Uv).clone();
    assert!(
        uv.interpreter.to_string_lossy().contains("uv-0.13.7-"),
        "the pinned version names the archive directory: {}",
        uv.interpreter.display()
    );
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    let ready = status(&mut client, 2, "ready").await;
    assert_eq!(ready["source"], "download", "{ready}");
    assert_eq!(ready["version"], "0.13.7", "{ready}");
    assert_eq!(ready["path"], uv.interpreter.to_str().unwrap(), "{ready}");
    let output = tokio::process::Command::new(&uv.interpreter)
        .arg("--version")
        .output()
        .await
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let version = String::from_utf8_lossy(&output.stdout);
    assert!(version.contains("uv 0.13.7"), "{version}");
    let uvx = uv
        .interpreter
        .with_file_name(if cfg!(windows) { "uvx.exe" } else { "uvx" });
    assert!(uvx.is_file(), "uvx sits beside uv: {}", uvx.display());
    let records: Value =
        serde_json::from_slice(&std::fs::read(home.join("runtimes/runtimes.json")).unwrap())
            .unwrap();
    assert!(
        records["uv"].get("packages").is_none(),
        "a tool has no packages: {records}"
    );
    assert!(
        records["uv"]["sha256"]
            .as_str()
            .is_some_and(|hash| hash.len() == 64),
        "the record carries the verified digest: {records}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires node 22.19+ and the npm registry"]
async fn node_runtime_manager_restarts_a_failed_runtime() {
    let home = PathBuf::from("/tmp").join(format!("drm-{}", uuid::Uuid::new_v4()));
    let plugins = home.join("sources");
    std::fs::create_dir_all(&plugins).unwrap();
    let defaults = home.join("default-plugins.json");
    std::fs::write(
        &defaults,
        r#"{"runtimes": {"node": {"source": "system", "auto": true},
                         "python": {"source": "system", "auto": false}}}"#,
    )
    .unwrap();
    let node_marker = home.join("node-started");
    std::fs::write(
        plugins.join("probe.mjs"),
        format!(
            "import {{ writeFileSync }} from 'node:fs'\n\
             export default {{ name: 'probe', apply() {{ writeFileSync({:?}, String(process.pid)) }} }}\n",
            node_marker
        ),
    )
    .unwrap();
    let rows = vec![json!({"id": "probe", "name": plugins.join("probe.mjs"), "provides": {}})];
    let runtimes = load_runtimes(&home, &defaults, None);
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, rows)),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    appears(&node_marker).await;
    let list = client.rpc("runtime.list", json!({})).await;
    assert_ok(&list);
    assert_eq!(list["result"][0]["name"], "node");
    let ready = status(&mut client, 0, "ready").await;
    assert_eq!(
        ready["path"],
        on_path("node").to_str().unwrap(),
        "the entry names the checked interpreter: {ready}"
    );

    let pid = std::fs::read_to_string(&node_marker).unwrap();
    std::fs::remove_file(&node_marker).unwrap();
    assert!(
        std::process::Command::new("kill")
            .args(["-KILL", &pid])
            .status()
            .unwrap()
            .success()
    );
    let down = status(&mut client, 0, "down").await;
    assert!(
        down["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "{down}"
    );
    assert!(!node_marker.exists());
    assert_ok(&client.rpc("runtime.install", json!({"name": "node"})).await);
    appears(&node_marker).await;
    assert_ne!(std::fs::read_to_string(&node_marker).unwrap(), pid);
    status(&mut client, 0, "ready").await;

    let records: Value =
        serde_json::from_slice(&std::fs::read(home.join("runtimes/runtimes.json")).unwrap())
            .unwrap();
    assert_eq!(records["node"]["source"], "system");
    let checked = std::process::Command::new("node")
        .arg("--version")
        .output()
        .unwrap();
    let checked = String::from_utf8(checked.stdout).unwrap();
    assert_eq!(
        records["node"]["version"],
        checked.trim().trim_start_matches('v')
    );
    let list = client.rpc("runtime.list", json!({})).await;
    assert_eq!(list["result"][0]["version"], records["node"]["version"]);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires python3 3.12+ with pip on PATH and the PyPI registry"]
async fn python_plugin_starts_after_runtime_install_and_daemon_restart() {
    let home = PathBuf::from("/tmp").join(format!("drm-{}", uuid::Uuid::new_v4()));
    let plugin = home.join("plugins/.python/probe_py");
    std::fs::create_dir_all(&plugin).unwrap();
    let defaults = write_defaults(&home, r#"{"python": {"source": "system", "auto": false}}"#);
    let python_marker = home.join("python-started");
    std::fs::write(
        plugin.join("entry.py"),
        format!(
            "import pathlib\n\ninject = []\nprovides = {{}}\n\n\n\
             async def apply(ctx, config):\n    pathlib.Path({:?}).write_text('yes')\n",
            python_marker.to_str().unwrap()
        ),
    )
    .unwrap();
    let start = || {
        let runtimes = load_runtimes(&home, &defaults, None);
        let rows = vec![json!({"id": "probe-py", "name": "py:probe_py.entry", "provides": {}})];
        launch(
            Arc::new(MockTools),
            ServerConfig {
                target_home: Some(home.clone()),
                session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, rows)),
                ..Default::default()
            },
        )
    };
    let server = start().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let off = status(&mut client, 1, "off").await;
    assert!(off["path"].is_null(), "{off}");
    assert!(!python_marker.exists());

    assert_ok(
        &client
            .rpc("runtime.install", json!({"name": "python"}))
            .await,
    );
    appears(&python_marker).await;
    let ready = status(&mut client, 1, "ready").await;
    assert_eq!(ready["source"], "system", "{ready}");
    let records: Value =
        serde_json::from_slice(&std::fs::read(home.join("runtimes/runtimes.json")).unwrap())
            .unwrap();
    assert_eq!(records["python"]["source"], "system");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    std::fs::remove_file(&python_marker).unwrap();
    let server = start().await;
    appears(&python_marker).await;
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires node 22.19+ and the npm registry"]
async fn node_runtime_manager_reads_the_configuration_when_it_applies_it() {
    let home = PathBuf::from("/tmp").join(format!("drm-config-{}", uuid::Uuid::new_v4()));
    let plugins = home.join("sources");
    std::fs::create_dir_all(&plugins).unwrap();
    let defaults = home.join("default-plugins.json");
    std::fs::write(
        &defaults,
        r#"{"runtimes": {"node": {"source": "system", "auto": true},
                         "python": {"source": "system", "auto": false}}}"#,
    )
    .unwrap();
    let marker = home.join("node-started");
    std::fs::write(
        plugins.join("probe.mjs"),
        format!(
            "import {{ writeFileSync }} from 'node:fs'\n\
             export default {{ name: 'probe', apply() {{ writeFileSync({:?}, String(process.pid)) }} }}\n",
            marker
        ),
    )
    .unwrap();
    let rows = vec![json!({"id": "probe", "name": plugins.join("probe.mjs"), "provides": {}})];
    let runtimes = Arc::new(
        Runtimes::load(
            &home,
            &dim_app_server::plugin_manager::Defaults::read(&defaults)
                .unwrap()
                .runtimes,
            None,
        )
        .unwrap(),
    );
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, rows)),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    appears(&marker).await;
    let ready = status(&mut client, 0, "ready").await;

    std::fs::write(
        home.join("runtimes/config.json"),
        r#"{"node": {"source": "elsewhere"}}"#,
    )
    .unwrap();
    let refused = client.rpc("runtime.install", json!({"name": "node"})).await;
    assert_eq!(
        refused["error"]["data"]["appError"], "runtime_configuration",
        "{refused}"
    );
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("elsewhere")),
        "{refused}"
    );
    assert_eq!(
        status(&mut client, 0, "ready").await,
        ready,
        "the runtime is as it was"
    );

    std::fs::write(
        home.join("runtimes/config.json"),
        r#"{"node": {"source": "system"}}"#,
    )
    .unwrap();
    let applied = client.rpc("runtime.install", json!({"name": "node"})).await;
    assert_ok(&applied);
    assert_eq!(
        status(&mut client, 0, "ready").await,
        ready,
        "the same process keeps running"
    );

    let configured = client
        .rpc(
            "runtime.configure",
            json!({"name": "node", "source": "system", "auto": true}),
        )
        .await;
    assert_ok(&configured);
    assert_eq!(configured["result"]["name"], "node", "{configured}");
    assert_eq!(configured["result"]["auto"], true, "{configured}");
    let file: Value =
        serde_json::from_slice(&std::fs::read(home.join("runtimes/config.json")).unwrap()).unwrap();
    assert_eq!(file["node"]["source"], "system", "{file}");
    assert_eq!(file["node"]["auto"], true, "{file}");
    assert_eq!(
        status(&mut client, 0, "ready").await,
        ready,
        "configuring what is already in effect changes nothing"
    );

    let listed = client.rpc("runtime.list", json!({})).await;
    assert_eq!(listed["result"][0]["auto"], true, "{listed}");
    assert_eq!(listed["result"][1]["auto"], false, "{listed}");
    let untouched = listed["result"][1].clone();

    let configured = client
        .rpc("runtime.configure", json!({"name": "node", "auto": false}))
        .await;
    assert_ok(&configured);
    assert_eq!(configured["result"]["auto"], false, "{configured}");
    let listed = client.rpc("runtime.list", json!({})).await;
    assert_eq!(
        listed["result"][1], untouched,
        "applying one runtime leaves the other as it was: {listed}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "downloads the Node archive and installs its packages"]
async fn runtime_switches_from_system_to_downloaded_node() {
    let home = PathBuf::from("/tmp").join(format!("drm-switch-{}", uuid::Uuid::new_v4()));
    let plugins = home.join("sources");
    std::fs::create_dir_all(&plugins).unwrap();
    let defaults = home.join("default-plugins.json");
    std::fs::write(
        &defaults,
        r#"{"runtimes": {"node": {"source": "system", "auto": true},
                         "python": {"source": "system", "auto": false}}}"#,
    )
    .unwrap();
    let marker = home.join("node-started");
    std::fs::write(
        plugins.join("probe.mjs"),
        format!(
            "import {{ writeFileSync }} from 'node:fs'\n\
             export default {{ name: 'probe', apply() {{ writeFileSync({:?}, String(process.pid)) }} }}\n",
            marker
        ),
    )
    .unwrap();
    let rows = vec![json!({"id": "probe", "name": plugins.join("probe.mjs"), "provides": {}})];
    let runtimes = Arc::new(
        Runtimes::load(
            &home,
            &dim_app_server::plugin_manager::Defaults::read(&defaults)
                .unwrap()
                .runtimes,
            None,
        )
        .unwrap(),
    );
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, rows)),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    appears(&marker).await;
    status(&mut client, 0, "ready").await;
    let before = std::fs::read_to_string(&marker).unwrap();
    let python = client.rpc("runtime.list", json!({})).await["result"][1].clone();

    let switched = client
        .rpc(
            "runtime.configure",
            json!({"name": "node", "source": "download"}),
        )
        .await;
    assert_ok(&switched);
    assert!(
        switched["result"]["path"].is_null(),
        "the record of the source it left reports no path: {switched}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    let after = loop {
        let seen = std::fs::read_to_string(&marker).unwrap_or_default();
        if seen != before {
            break seen;
        }
        if tokio::time::Instant::now() >= deadline {
            let listed = client.rpc("runtime.list", json!({})).await;
            panic!("the new interpreter never replaced process {seen}: {listed}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_ne!(after, before, "the new interpreter started a new process");
    let ready = status(&mut client, 0, "ready").await;
    assert_eq!(ready["source"], "download", "{ready}");
    assert_eq!(ready["version"], "24.21.0", "{ready}");
    let path = Path::new(ready["path"].as_str().expect("the resolved interpreter"));
    assert!(path.is_absolute(), "{ready}");
    assert_eq!(path.file_name().unwrap(), "node", "{ready}");
    assert!(
        path.starts_with(home.join("runtimes"))
            && path.to_string_lossy().contains("node-v24.21.0-"),
        "the acquired archive's interpreter: {ready}"
    );
    let listed = client.rpc("runtime.list", json!({})).await;
    assert_eq!(
        listed["result"][1], python,
        "the other runtime is untouched: {listed}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

fn fixture_home(name: &str, environment: Environment) -> (PathBuf, Arc<Runtimes>) {
    let home = std::env::temp_dir().join(format!("drm-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "system", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "download", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment));
    let packages = runtimes.plan(Kind::Node).packages.clone().unwrap();
    std::fs::create_dir_all(packages).unwrap();
    (home, runtimes)
}

async fn serve(home: &Path, runtimes: Arc<Runtimes>) -> RunningServer {
    launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.to_owned()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await
}

fn staging(home: &Path) -> PathBuf {
    let dir = home.join("plugins/.staging/fixture");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("package.json"),
        r#"{"name": "ocr-fixture", "version": "1.0.0", "dependencies": {"fixture-dep": "file:fixture-dep"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("package-lock.json"),
        r#"{"name": "ocr-fixture", "version": "1.0.0", "lockfileVersion": 3, "packages": {"": {"name": "ocr-fixture", "version": "1.0.0", "dependencies": {"fixture-dep": "file:fixture-dep"}}}}"#,
    )
    .unwrap();
    dir
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_packages_installs_the_plugins_lock_with_the_nodes_own_npm() {
    let fixture = FixtureNode::with(
        "24.21.0",
        "mkdir -p node_modules/fixture-dep\n\
         echo 'export default 1' > node_modules/fixture-dep/index.js",
    );
    let (home, runtimes) = fixture_home("packages-install", environment(fixture.search_path()));
    let server = serve(&home, runtimes).await;
    let service = server
        .service::<RuntimeService>()
        .expect("the runtime service");
    let dir = staging(&home);

    service
        .install_packages(&dir, &CancellationToken::new())
        .await
        .unwrap();

    let runs = fixture.runs();
    assert_eq!(runs.len(), 1, "npm ran once: {runs:?}");
    let prefix = format!(
        "{} ci --ignore-scripts --omit=dev --no-audit --no-fund --workspaces=false --registry ",
        dir.canonicalize().unwrap().display()
    );
    assert!(runs[0].starts_with(&prefix), "{runs:?}");
    assert!(
        runs[0][prefix.len()..].starts_with("https://"),
        "the registry is a URL: {runs:?}"
    );
    assert!(
        dir.join("node_modules/fixture-dep/index.js").is_file(),
        "npm installed into the plugin's directory"
    );
    assert_eq!(
        entries(&dir),
        ["node_modules", "package-lock.json", "package.json"],
        "the install left nothing else, the cache included"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_packages_tries_the_environment_registry_first_and_names_each() {
    let registry = "https://env.invalid";
    let fixture = FixtureNode::with(
        "24.21.0",
        &format!(
            "case \" $* \" in *\" --registry {registry} \"*) \
             echo 'registry unavailable' >&2; exit 1;; esac"
        ),
    );
    let mut environment = environment(fixture.search_path());
    environment.npm_registry = Some(registry.into());
    let (home, runtimes) = fixture_home("packages-registries", environment);
    let server = serve(&home, runtimes).await;
    let service = server
        .service::<RuntimeService>()
        .expect("the runtime service");
    let dir = staging(&home);
    let cancel = CancellationToken::new();

    service.install_packages(&dir, &cancel).await.unwrap();
    let runs = fixture.runs();
    assert_eq!(
        runs.len(),
        2,
        "the refused registry, then a pinned one: {runs:?}"
    );
    assert!(
        runs[0].ends_with(&format!(" --registry {registry}")),
        "{runs:?}"
    );
    assert!(
        runs[1].ends_with(" --registry https://registry.npmjs.org"),
        "{runs:?}"
    );

    fixture.npm("echo refused >&2\nexit 1");
    let error = service.install_packages(&dir, &cancel).await.unwrap_err();
    assert_eq!(error.code, "install_failed", "{error}");
    assert!(error.message.contains(registry), "{error}");
    assert!(
        error.message.contains("https://registry.npmjs.org"),
        "{error}"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_packages_cancelled_kills_npm_and_leaves_the_directory() {
    let fixture = FixtureNode::with("24.21.0", "exit 0");
    let running = fixture.path("running");
    std::fs::write(&running, "").unwrap();
    let pid = fixture.path("pid");
    fixture.npm(&format!(
        "echo $$ > '{0}.tmp' && mv '{0}.tmp' '{0}'\nexec tail -f '{1}'",
        pid.display(),
        running.display()
    ));
    let (home, runtimes) = fixture_home("packages-cancel", environment(fixture.search_path()));
    let server = serve(&home, runtimes).await;
    let service = server
        .service::<RuntimeService>()
        .expect("the runtime service");
    let dir = staging(&home);
    let cancel = CancellationToken::new();
    let call = tokio::spawn({
        let service = service.clone();
        let dir = dir.clone();
        let cancel = cancel.clone();
        async move { service.install_packages(&dir, &cancel).await }
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !pid.is_file() {
        assert!(tokio::time::Instant::now() < deadline, "npm never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let process: u32 = std::fs::read_to_string(&pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    cancel.cancel();
    let error = call.await.unwrap().unwrap_err();
    assert_eq!(error.code, "cancelled", "{error}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while std::process::Command::new("kill")
        .args(["-0", &process.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "npm {process} outlived the call"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(
        entries(&dir),
        ["package-lock.json", "package.json"],
        "the directory is left to its caller"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_packages_without_node_names_the_acquisition_failure() {
    let fixture = FixtureNode::with("22.18.0", "exit 0");
    let (home, runtimes) = fixture_home("packages-unavailable", environment(fixture.search_path()));
    let server = serve(&home, runtimes).await;
    let service = server
        .service::<RuntimeService>()
        .expect("the runtime service");
    let dir = staging(&home);

    let error = service
        .install_packages(&dir, &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, "node_unavailable", "{error}");
    assert!(error.message.contains("22.18.0"), "{error}");
    assert!(error.message.contains("22.19"), "{error}");
    assert!(
        fixture.runs().is_empty(),
        "npm never ran: {:?}",
        fixture.runs()
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "downloads the Python archive and installs its packages"]
async fn python_runtime_manager_marks_the_downloaded_interpreter_as_externally_managed() {
    let home = std::env::temp_dir().join(format!("drm-marker-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let defaults = home.join("default-plugins.json");
    std::fs::write(
        &defaults,
        r#"{"runtimes": {"node": {"source": "system", "auto": false},
                         "python": {"source": "download", "auto": false}}}"#,
    )
    .unwrap();
    let runtimes = Arc::new(
        Runtimes::load(
            &home,
            &dim_app_server::plugin_manager::Defaults::read(&defaults)
                .unwrap()
                .runtimes,
            None,
        )
        .unwrap(),
    );
    let python = runtimes.plan(Kind::Python).clone();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &client
            .rpc("runtime.install", json!({"name": "python"}))
            .await,
    );
    let ready = status(&mut client, 1, "ready").await;
    assert_eq!(ready["source"], "download", "{ready}");
    let archive = archive_directory(&python.interpreter);
    let stdlib = if cfg!(windows) {
        archive.join("Lib")
    } else {
        archive.join("lib").join(format!(
            "python3.{}",
            python.version.split('.').nth(1).expect("a pinned version")
        ))
    };
    let marker = stdlib.join("EXTERNALLY-MANAGED");
    let text = std::fs::read_to_string(&marker)
        .unwrap_or_else(|error| panic!("{}: {error}", marker.display()));
    assert!(
        text.starts_with("[externally-managed]") && text.contains("Error="),
        "{text}"
    );
    assert!(stdlib.is_dir(), "the marker is in the interpreter's stdlib");
    let output = tokio::process::Command::new(&python.interpreter)
        .args([
            "-c",
            "import sysconfig; print(sysconfig.get_path('stdlib'))",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reported = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    assert_eq!(
        std::fs::canonicalize(reported).unwrap(),
        std::fs::canonicalize(&stdlib).unwrap(),
        "the marker's directory is the interpreter's sysconfig stdlib"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

async fn watch_item(client: &mut Client, id: u64) -> Value {
    loop {
        let notice = client.notice("management.progress").await;
        if notice["params"]["id"] == id {
            assert_eq!(
                notice["params"]["method"], "runtime.watch",
                "an item belongs to the watch call: {notice}"
            );
            return notice["params"]["data"].clone();
        }
    }
}

async fn watch_until(
    client: &mut Client,
    id: u64,
    mut accept: impl FnMut(&Value) -> bool,
) -> (Vec<Value>, Value) {
    let mut items = Vec::new();
    loop {
        items.push(watch_item(client, id).await);
        let listed = client.rpc("runtime.list", json!({})).await;
        assert_ok(&listed);
        if accept(&listed["result"]) {
            return (items, listed["result"].clone());
        }
    }
}

pub(super) struct FixtureNode {
    directory: PathBuf,
    log: PathBuf,
}

impl FixtureNode {
    pub(super) fn new() -> Self {
        let directory = Self::directory();
        write_script(
            &directory.join("bin"),
            "node",
            "if [ \"$1\" = \"--version\" ]; then echo v22.19.0; fi",
        );
        std::fs::write(directory.join("lib/node_modules/npm/bin/npm-cli.js"), "").unwrap();
        let log = directory.join("npm.log");
        Self { directory, log }
    }

    pub(super) fn with(version: &str, npm: &str) -> Self {
        let directory = Self::directory();
        write_script(
            &directory.join("bin"),
            "node",
            &format!("if [ \"$1\" = --version ]; then echo v{version}; exit 0; fi\nexec \"$@\""),
        );
        let log = directory.join("npm.log");
        let fixture = Self { directory, log };
        fixture.npm(npm);
        fixture
    }

    fn directory() -> PathBuf {
        let directory = std::env::temp_dir().join(format!("dm-node-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(directory.join("bin")).unwrap();
        std::fs::create_dir_all(directory.join("lib/node_modules/npm/bin")).unwrap();
        directory
    }

    pub(super) fn npm(&self, body: &str) {
        write_script(
            &self.directory.join("lib/node_modules/npm/bin"),
            "npm-cli.js",
            &format!("echo \"$PWD $*\" >> '{}'\n{body}", self.log.display()),
        );
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    pub(super) fn search_path(&self) -> std::ffi::OsString {
        self.directory.join("bin").into_os_string()
    }

    fn runs(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

impl Drop for FixtureNode {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

struct Probe(Arc<std::sync::Mutex<Option<rutis::Ctx>>>);

impl rutis::host::DynPlugin for Probe {
    fn name(&self) -> &str {
        "test.runtime-watch-probe"
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            *self.0.lock().unwrap() = Some(ctx.clone());
            Ok(rutis::host::Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_streams_a_tool_install_to_the_watching_connection_only() {
    let fixture = FixtureUv::new("0.13.7");
    let home = std::env::temp_dir().join(format!("drm-watch-uv-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(fixture.search_path())));
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut other = Client::new_version(&server, false, 3).await;

    let id = client.send("runtime.watch", json!({})).await;
    assert_eq!(
        watch_item(&mut client, id).await,
        json!({"kind": "watching", "seq": 0})
    );
    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    let (items, listed) = watch_until(&mut client, id, |list| list[2]["status"] == "ready").await;
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["kind"], "runtime", "{item}");
        assert_eq!(item["name"], "uv", "{item}");
        assert_eq!(
            item["seq"],
            (index + 1) as u64,
            "one item per change, in order: {item}"
        );
    }
    assert_eq!(
        listed[2]["path"],
        fixture.directory.join("uv").to_str().unwrap(),
        "{listed}"
    );
    assert_ok(&other.rpc("daemon.ping", json!({})).await);
    assert!(
        other
            .notices
            .iter()
            .all(|notice| notice["method"] != "management.progress"),
        "a connection that did not watch received items: {:?}",
        other.notices
    );

    drop(client);
    drop(other);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_streams_a_failed_acquisition() {
    let fixture = FixtureUv::with_fallback("0.13.7", Some("0.10.9"));
    let home = std::env::temp_dir().join(format!("drm-watch-failed-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(fixture.search_path())));
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let id = client.send("runtime.watch", json!({})).await;
    watch_item(&mut client, id).await;
    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    watch_until(&mut client, id, |list| list[2]["status"] == "ready").await;

    std::fs::remove_file(fixture.directory.join("uv")).unwrap();
    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    let (items, listed) = watch_until(&mut client, id, |list| list[2]["status"] == "failed").await;
    assert!(!items.is_empty(), "the failed acquisition sent no item");
    let reason = listed[2]["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("0.10.9"), "{listed}");
    assert!(reason.contains("0.11"), "{listed}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_streams_a_configuration_change() {
    let _fixture = FixtureUv::new("0.13.7");
    let home = std::env::temp_dir().join(format!("drm-watch-config-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(_fixture.search_path())));
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let id = client.send("runtime.watch", json!({})).await;
    watch_item(&mut client, id).await;
    assert_ok(
        &client
            .rpc("runtime.configure", json!({"name": "uv", "auto": true}))
            .await,
    );
    let (items, listed) = watch_until(&mut client, id, |list| {
        list[2]["auto"] == true && list[2]["status"] == "ready"
    })
    .await;
    assert!(!items.is_empty(), "the configuration change sent no item");
    assert_eq!(listed[2]["auto"], true, "{listed}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_watch_takes_over_the_first() {
    let _fixture = FixtureUv::new("0.13.7");
    let home = std::env::temp_dir().join(format!("drm-watch-twice-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(_fixture.search_path())));
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let first = client.send("runtime.watch", json!({})).await;
    assert_eq!(
        watch_item(&mut client, first).await,
        json!({"kind": "watching", "seq": 0})
    );
    let second = client.send("runtime.watch", json!({})).await;
    assert_eq!(
        watch_item(&mut client, second).await,
        json!({"kind": "watching", "seq": 0})
    );
    let taken = client.response(first).await;
    assert_eq!(
        taken["result"],
        json!({}),
        "the first watch answers the takeover: {taken}"
    );
    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    let (items, _) = watch_until(&mut client, second, |list| list[2]["status"] == "ready").await;
    for (index, item) in items.iter().enumerate() {
        assert_eq!(
            item["seq"],
            (index + 1) as u64,
            "one item per change on the surviving watch: {item}"
        );
    }

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_watcher_fails_nothing_for_another_watcher() {
    let fixture = FixtureUv::new("0.13.7");
    let home = std::env::temp_dir().join(format!("drm-watch-closed-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(fixture.search_path())));
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut gone = Client::new_version(&server, false, 3).await;
    let mut survivor = Client::new_version(&server, false, 3).await;
    let gone_id = gone.send("runtime.watch", json!({})).await;
    watch_item(&mut gone, gone_id).await;
    let survivor_id = survivor.send("runtime.watch", json!({})).await;
    watch_item(&mut survivor, survivor_id).await;
    drop(gone);

    assert_ok(&survivor.rpc("runtime.install", json!({"name": "uv"})).await);
    let (_, listed) = watch_until(&mut survivor, survivor_id, |list| {
        list[2]["status"] == "ready"
    })
    .await;
    assert_eq!(
        listed[2]["path"],
        fixture.directory.join("uv").to_str().unwrap(),
        "{listed}"
    );
    assert_ok(
        &survivor
            .rpc("runtime.configure", json!({"name": "uv", "auto": true}))
            .await,
    );
    let (items, listed) = watch_until(&mut survivor, survivor_id, |list| {
        list[2]["auto"] == true && list[2]["status"] == "ready"
    })
    .await;
    assert!(!items.is_empty(), "the change after the close sent no item");
    assert_eq!(listed[2]["auto"], true, "{listed}");

    drop(survivor);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reload_answers_the_open_call_operation_interrupted() {
    let fixture = FixtureUv::new("0.13.7");
    let home = std::env::temp_dir().join(format!("drm-watch-reload-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(fixture.search_path())));
    let probe = Arc::new(std::sync::Mutex::new(None));
    let (server, _) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
        {
            let probe = probe.clone();
            move |builder| {
                builder.plugin(move |_| {
                    Ok(Box::new(Probe(probe.clone())) as Box<dyn rutis::host::DynPlugin>)
                });
            }
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let id = client.send("runtime.watch", json!({})).await;
    watch_item(&mut client, id).await;

    let row = server
        .diagnostics()
        .plugins
        .iter()
        .find(|plugin| plugin.name == "RuntimeManager")
        .map(|plugin| plugin.id)
        .expect("the RuntimeManager row");
    let ctx = probe
        .lock()
        .unwrap()
        .clone()
        .expect("the probe kept the runtime context");
    ctx.view(row)
        .expect("the RuntimeManager fiber")
        .restart()
        .await
        .unwrap();
    let interrupted = client.response(id).await;
    assert_eq!(
        interrupted["error"]["data"]["appError"], "operation_interrupted",
        "{interrupted}"
    );

    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let listed = client.rpc("runtime.list", json!({})).await;
            if listed.get("result").is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the runtime namespace is served again");

    let again = client.send("runtime.watch", json!({})).await;
    assert_eq!(
        watch_item(&mut client, again).await,
        json!({"kind": "watching", "seq": 0})
    );
    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    let (items, listed) =
        watch_until(&mut client, again, |list| list[2]["status"] == "ready").await;
    assert!(!items.is_empty(), "the new watch received no item");
    assert_eq!(
        listed[2]["path"],
        fixture.directory.join("uv").to_str().unwrap(),
        "{listed}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_streams_a_row_going_down() {
    let node = FixtureNode::new();
    let home = std::env::temp_dir().join(format!("drm-watch-down-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "system", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "download", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(node.search_path())));
    assert_eq!(
        runtimes.plan(Kind::Node).interpreter,
        node.directory.join("bin/node"),
        "the plan resolves the fixture node"
    );
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let id = client.send("runtime.watch", json!({})).await;
    watch_item(&mut client, id).await;
    assert_ok(&client.rpc("runtime.install", json!({"name": "node"})).await);
    let (items, listed) = watch_until(&mut client, id, |list| list[0]["status"] == "down").await;
    assert!(!items.is_empty(), "the row going down sent no item");
    assert!(
        listed[0]["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "{listed}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_install_persists_auto_start_across_daemon_restarts() {
    let fixture = FixtureUv::new("0.13.7");
    let home = std::env::temp_dir().join(format!("drm-install-persist-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "download", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "system", "auto": false}}"#,
    );

    let runtimes = load_runtimes(&home, &defaults, Some(environment(fixture.search_path())));
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let initial = client.rpc("runtime.list", json!({})).await;
    assert_ok(&initial);
    assert_eq!(initial["result"][2]["auto"], false, "{initial}");
    assert_eq!(initial["result"][2]["status"], "off", "{initial}");

    assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
    let ready = status(&mut client, 2, "ready").await;
    assert_eq!(ready["auto"], true, "{ready}");
    let config_file: Value =
        serde_json::from_slice(&std::fs::read(home.join("runtimes/config.json")).unwrap()).unwrap();
    assert_eq!(config_file["uv"]["auto"], true, "{config_file}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let reloaded = load_runtimes(&home, &defaults, Some(environment(fixture.search_path())));
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, reloaded, vec![])),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let after_restart = status(&mut client, 2, "ready").await;
    assert_eq!(after_restart["auto"], true, "{after_restart}");

    let disabled = client
        .rpc("runtime.configure", json!({"name": "uv", "auto": false}))
        .await;
    assert_ok(&disabled);
    assert_eq!(disabled["result"]["auto"], false, "{disabled}");
    let config_file: Value =
        serde_json::from_slice(&std::fs::read(home.join("runtimes/config.json")).unwrap()).unwrap();
    assert_eq!(config_file["uv"]["auto"], false, "{config_file}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_runtime_install_persists_auto_start_and_surfaces_write_errors() {
    struct ServiceProbe {
        service: rutis::host::Key<RuntimeService>,
        slot: Arc<std::sync::Mutex<Option<Arc<RuntimeService>>>>,
    }
    impl rutis::host::DynPlugin for ServiceProbe {
        fn name(&self) -> &str {
            "test.runtime-service-probe"
        }
        fn injects(&self) -> Vec<rutis::host::TypeKey> {
            vec![self.service.erase()]
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            Box::pin(async move {
                let service = ctx.require_at(&self.service)?;
                *self.slot.lock().unwrap() = Some(service);
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    for fail_persist in [false, true] {
        let home = std::env::temp_dir().join(format!(
            "drm-concurrent-persist-{fail_persist}-{}",
            uuid::Uuid::new_v4()
        ));
        let bin = home.join("bin");
        let started = home.join("uv-started");
        let release = home.join("uv-release");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(home.join("runtimes")).unwrap();
        write_script(
            &bin,
            "uv",
            &format!(
                "echo started > {:?}\nwhile [ ! -f {:?} ]; do sleep 0.02; done\necho \"uv 0.13.7\"",
                started, release
            ),
        );
        write_script(&bin, "uvx", "exit 0");
        let defaults = write_defaults(
            &home,
            r#"{"node": {"source": "download", "auto": false},
                "python": {"source": "download", "auto": false},
                "uv": {"source": "system", "auto": false}}"#,
        );
        let runtimes = load_runtimes(&home, &defaults, Some(environment(bin.into_os_string())));
        let slot = Arc::new(std::sync::Mutex::new(None));
        let (server, _) = launch_with(
            Arc::new(MockTools),
            ServerConfig {
                target_home: Some(home.clone()),
                session_typescript: Some(SessionTypeScriptConfig::acquired(
                    &home,
                    runtimes,
                    vec![],
                )),
                ..Default::default()
            },
            {
                let slot = slot.clone();
                move |builder| {
                    builder.plugin(move |names| {
                        Ok(Box::new(ServiceProbe {
                            service: names.key()?,
                            slot: slot.clone(),
                        })
                            as Box<dyn rutis::host::DynPlugin>)
                    });
                }
            },
        )
        .await;
        let mut client = Client::new_version(&server, false, 3).await;
        let service = slot
            .lock()
            .unwrap()
            .clone()
            .expect("ServiceProbe captured RuntimeService");
        service.install(Kind::Uv).unwrap();
        appears(&started).await;
        let acquiring = status(&mut client, 2, "acquiring").await;
        assert_eq!(acquiring["auto"], false, "{acquiring}");

        assert_ok(&client.rpc("runtime.install", json!({"name": "uv"})).await);
        if fail_persist {
            std::fs::create_dir(home.join("runtimes/config.json")).unwrap();
        }
        std::fs::write(&release, "go").unwrap();

        if fail_persist {
            let ready = status(&mut client, 2, "ready").await;
            assert!(
                ready["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("auto-start was not persisted")),
                "{ready}"
            );
            assert_eq!(ready["auto"], false, "{ready}");
        } else {
            let ready = status(&mut client, 2, "ready").await;
            assert_eq!(ready["auto"], true, "{ready}");
            let config_file: Value =
                serde_json::from_slice(&std::fs::read(home.join("runtimes/config.json")).unwrap())
                    .unwrap();
            assert_eq!(config_file["uv"]["auto"], true, "{config_file}");
        }

        drop(client);
        server.shutdown();
        server.join().await.unwrap();
        std::fs::remove_dir_all(home).unwrap();
    }

    let home = std::env::temp_dir().join(format!(
        "drm-concurrent-node-waiter-{}",
        uuid::Uuid::new_v4()
    ));
    let node_root = home.join("fixture-node");
    let bin = node_root.join("bin");
    let npm_dir = node_root.join("lib/node_modules/npm/bin");
    let pkg_dir = home.join("plugin-pkg");
    let started = home.join("node-started");
    let release = home.join("node-release");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&npm_dir).unwrap();
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    write_script(
        &bin,
        "node",
        &format!(
            "if [ \"$1\" = --version ]; then echo started > {:?}; while [ ! -f {:?} ]; do sleep 0.02; done; echo v22.19.0; exit 0; fi\nexec \"$@\"",
            started, release
        ),
    );
    write_script(&npm_dir, "npm-cli.js", "exit 0");
    let defaults = write_defaults(
        &home,
        r#"{"node": {"source": "system", "auto": false},
            "python": {"source": "download", "auto": false},
            "uv": {"source": "download", "auto": false}}"#,
    );
    let runtimes = load_runtimes(&home, &defaults, Some(environment(bin.into_os_string())));
    std::fs::create_dir_all(
        runtimes
            .plan(Kind::Node)
            .packages
            .as_ref()
            .expect("node packages"),
    )
    .unwrap();
    let slot = Arc::new(std::sync::Mutex::new(None));
    let (server, _) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.clone()),
            session_typescript: Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![])),
            ..Default::default()
        },
        {
            let slot = slot.clone();
            move |builder| {
                builder.plugin(move |names| {
                    Ok(Box::new(ServiceProbe {
                        service: names.key()?,
                        slot: slot.clone(),
                    }) as Box<dyn rutis::host::DynPlugin>)
                });
            }
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let service = slot
        .lock()
        .unwrap()
        .clone()
        .expect("ServiceProbe captured RuntimeService");
    let cancel = tokio_util::sync::CancellationToken::new();
    let waiter = {
        let service = service.clone();
        let pkg_dir = pkg_dir.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { service.install_packages(&pkg_dir, &cancel).await })
    };
    appears(&started).await;
    assert_ok(&client.rpc("runtime.install", json!({"name": "node"})).await);
    std::fs::create_dir(home.join("runtimes/config.json")).unwrap();
    std::fs::write(&release, "go").unwrap();

    waiter
        .await
        .unwrap()
        .expect("waiting install_packages consumer must still succeed when persist_auto fails");
    let listed = client.rpc("runtime.list", json!({})).await;
    assert_ok(&listed);
    let node_entry = &listed["result"][0];
    assert_ne!(node_entry["status"], "failed", "{node_entry}");
    assert_eq!(node_entry["auto"], false, "{node_entry}");
    assert!(
        node_entry["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("auto-start was not persisted")),
        "{node_entry}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}
