use dim_agent_capabilities::{
    file_storage::FileStoragePlugin,
    host::{SessionFileErrorCode, SessionFiles, StoredSessionFile},
};
use dim_agent_runtime::SessionConfig;
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::{TimelineStore, testing::chain_events};
use dim_app_server::storage::{
    ReadGapGuard, SessionStore, SessionStorePlugin, SqliteStoragePlugin,
};
use rusqlite::Connection;
use rutis::host::{CtxHost, FiberState};
use rutis::{Ctx, Plugin};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};
use tokio_util::sync::CancellationToken;

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/session-files-flow")
            .join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&directory).unwrap();
        Self(directory.canonicalize().unwrap())
    }
    fn database(&self) -> PathBuf {
        self.0.join("dimcode.sqlite")
    }
    fn files(&self) -> PathBuf {
        self.0.join("dimcode.sqlite.session-files")
    }
    fn rows(&self, sql: &str) -> Vec<String> {
        let connection = Connection::open(self.database()).unwrap();
        let mut query = connection.prepare(sql).unwrap();
        let mut rows: Vec<String> = query
            .query_map([], |row| {
                Ok(format!("{:?}", row.get::<_, rusqlite::types::Value>(0)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        rows.sort();
        rows
    }
    fn entries(&self) -> Vec<String> {
        let mut entries: Vec<String> = match std::fs::read_dir(self.files()) {
            Ok(entries) => entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| !name.starts_with(".dim-file-storage-"))
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(error) => panic!("{error}"),
        };
        entries.sort();
        entries
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Consumer(Arc<OnceLock<(Arc<SessionFiles>, Arc<SessionStore>)>>);
impl Plugin for Consumer {
    type Deps = (Arc<SessionFiles>, Arc<SessionStore>);
    fn name(&self) -> &str {
        "test.session-files-consumer"
    }
    async fn apply(&self, _: &Ctx, services: Self::Deps) -> rutis::Result {
        let _ = self.0.set(services);
        Ok(())
    }
}

struct Store {
    root: Ctx,
    consumer: rutis::host::FiberView,
    files: Arc<SessionFiles>,
    sessions: Arc<SessionStore>,
}
impl Store {
    async fn mount(home: &Home, file_storage: bool) -> Self {
        let root = Ctx::root().unwrap();
        if file_storage {
            (&root.plugin(FileStoragePlugin::new(vec![home.0.clone()])))
                .await
                .unwrap();
        }
        root.plugin(SqliteStoragePlugin::new(home.database()));
        let catalog = dim_app_server::catalog();
        let build = rutis_loader::resolve::Build::default();
        let names = dim_agent_runtime::Names::copy(&catalog, &build);
        root.plugin(SessionStorePlugin::new(&names, 0).unwrap());
        let captured = Arc::new(OnceLock::new());
        let consumer = root.plugin(Consumer(captured.clone()));
        let mut status = consumer.watch();
        while status.borrow().state != FiberState::Active {
            assert_ne!(status.borrow().state, FiberState::Failed);
            status.changed().await.unwrap();
        }
        let (files, sessions) = captured.get().unwrap().clone();
        Self {
            root,
            consumer,
            files,
            sessions,
        }
    }
    async fn session(&self, id: &str) {
        self.sessions
            .timeline_store()
            .create_session(id, &SessionConfig::default())
            .await
            .unwrap();
    }
    async fn put(
        &self,
        session: &str,
        name: &str,
        content: &[u8],
    ) -> Result<StoredSessionFile, SessionFileErrorCode> {
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*self.files)
            .put(
                session.into(),
                name.into(),
                content.to_vec(),
                CancellationToken::new(),
            )
            .await
            .map_err(|error| error.code)
    }
    async fn owns(&self, session: &str, path: &std::path::Path) -> bool {
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*self.files)
            .owns(session.into(), path.to_path_buf())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_put_stores_an_immutable_file_its_session_owns() {
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("s1").await;

    let stored = store.put("s1", "paste.txt", b"pasted text").await.unwrap();
    let id = uuid::Uuid::parse_str(&stored.file_id).unwrap();
    assert_eq!(id.get_version_num(), 4);
    assert_eq!(stored.file_id, id.hyphenated().to_string());
    assert_eq!(
        stored.path,
        home.files().join(&stored.file_id).join("paste.txt")
    );
    assert!(stored.path.is_absolute());
    assert_eq!(stored.bytes, 11);
    assert_eq!(std::fs::read(&stored.path).unwrap(), b"pasted text");
    assert!(
        std::fs::metadata(&stored.path)
            .unwrap()
            .permissions()
            .readonly()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&stored.path), 0o400);
        assert_eq!(mode(&home.files()), 0o700);
        assert_eq!(mode(stored.path.parent().unwrap()), 0o700);
    }
    assert_eq!(
        home.rows("SELECT file_id || '|' || ifnull(node, '-') || '|' || ifnull(writer, '-') FROM session_files"),
        [format!("Text(\"{}|-|-\")", stored.file_id)]
    );
    assert_eq!(
        home.rows("SELECT session_id || '|' || file_id FROM session_file_owners"),
        [format!("Text(\"s1|{}\")", stored.file_id)]
    );

    let again = store.put("s1", "paste.txt", b"pasted text").await.unwrap();
    assert_ne!(again.file_id, stored.file_id);
    assert_eq!(home.entries().len(), 2);

    store.session("s2").await;
    assert!(store.owns("s1", &stored.path).await);
    assert!(store.owns("s1", &again.path).await);
    assert!(!store.owns("s2", &stored.path).await);
    assert!(!store.owns("s1", &home.0.join("outside.txt")).await);
    let stranger = home
        .files()
        .join(uuid::Uuid::new_v4().to_string())
        .join("paste.txt");
    assert!(!store.owns("s1", &stranger).await);

    let rows = |home: &Home| {
        (
            home.rows("SELECT file_id FROM session_files"),
            home.rows("SELECT file_id FROM session_file_owners"),
            home.entries(),
        )
    };
    let before = rows(&home);
    assert_eq!(
        store.put("missing", "paste.txt", b"x").await,
        Err(SessionFileErrorCode::NotFound)
    );
    for name in [
        "",
        ".hidden",
        "..",
        "a/b",
        "a\\b",
        "naïve.txt",
        "auth.json",
        "AUTH.JSON",
        "Auth.Json.Lock",
        &"a".repeat(65),
    ] {
        assert_eq!(
            store.put("s1", name, b"x").await,
            Err(SessionFileErrorCode::Invalid),
            "{name:?}"
        );
    }
    assert_eq!(
        store
            .put("s1", "big.txt", &vec![0; 16 * 1024 * 1024 + 1])
            .await,
        Err(SessionFileErrorCode::TooLarge)
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .put("s1".into(), "paste.txt".into(), b"x".to_vec(), cancel)
            .await
            .map_err(|error| error.code),
        Err(SessionFileErrorCode::Cancelled)
    );
    assert_eq!(rows(&home), before);

    store
        .sessions
        .timeline_store()
        .rollback_session("s1")
        .await
        .unwrap();
    assert!(
        home.rows("SELECT file_id FROM session_file_owners")
            .is_empty()
    );
    assert!(!store.owns("s1", &stored.path).await);
    assert_eq!(
        store.put("s1", "paste.txt", b"x").await,
        Err(SessionFileErrorCode::NotFound)
    );
    store.root.shutdown().await.unwrap();
}

async fn eventually(done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the sweep did not finish");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweeps_remove_only_what_no_row_of_this_database_owns() {
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("s1").await;
    let kept = store.put("s1", "kept.txt", b"kept").await.unwrap();
    store.root.shutdown().await.unwrap();

    let dead = uuid::Uuid::new_v4().to_string();
    Connection::open(home.database())
        .unwrap()
        .execute(
            "INSERT INTO session_files VALUES (?1, NULL, 'dead-generation')",
            [&dead],
        )
        .unwrap();
    let orphan = uuid::Uuid::new_v4().to_string();
    for directory in [&dead, &orphan] {
        std::fs::create_dir(home.files().join(directory)).unwrap();
        std::fs::write(home.files().join(directory).join("paste.txt"), b"left").unwrap();
    }
    std::fs::write(home.files().join("stray"), b"stray").unwrap();
    let other = home
        .0
        .join("other.sqlite.session-files")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("paste.txt"), b"other database").unwrap();

    let store = Store::mount(&home, true).await;
    let fresh = store.put("s1", "fresh.txt", b"fresh").await.unwrap();
    let mut owned = vec![kept.file_id.clone(), fresh.file_id.clone()];
    owned.sort();
    let rows: Vec<_> = owned.iter().map(|id| format!("Text(\"{id}\")")).collect();
    eventually(|| {
        home.entries() == owned && home.rows("SELECT file_id FROM session_files") == rows
    })
    .await;
    assert_eq!(std::fs::read(&kept.path).unwrap(), b"kept");
    assert_eq!(
        std::fs::read(other.join("paste.txt")).unwrap(),
        b"other database"
    );

    store
        .sessions
        .timeline_store()
        .rollback_session("s1")
        .await
        .unwrap();
    eventually(|| {
        home.entries().is_empty() && home.rows("SELECT file_id FROM session_files").is_empty()
    })
    .await;
    assert!(other.join("paste.txt").exists());
    store.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_put_without_active_file_storage_reports_node_unavailable() {
    let home = Home::new();
    let store = Store::mount(&home, false).await;
    store.session("s1").await;
    assert_eq!(
        store.put("s1", "paste.txt", b"pasted").await,
        Err(SessionFileErrorCode::NodeUnavailable)
    );
    assert!(home.rows("SELECT file_id FROM session_files").is_empty());
    assert!(!home.files().exists());
    assert_eq!(store.consumer.watch().borrow().state, FiberState::Active);
    store.root.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_reads_its_own_file_without_an_approval_request() {
    use dim_agent_capabilities::{
        defaults,
        host_platform::{HostFacts, HostPlatform, ShellStatus, testing},
        permission::PermissionState,
        workspace_tools::WorkspaceToolsConfig,
    };
    use dim_agent_runtime::{AgentBuilder, AgentConfig, testing::MinimalHost};
    use dim_agent_types::{EventKind, InputMode, PermissionPolicy, PermissionPreset};

    let home = Home::new();
    let work = home.0.join("work");
    std::fs::create_dir(&work).unwrap();
    let store = Store::mount(&home, true).await;
    let platform = testing::platform_with(
        HostFacts::from_process(ShellStatus::Unavailable {
            code: "SESSION_FILES_TEST",
            reason: "Reading a Session file runs no command".into(),
        })
        .unwrap()
        .with_home(home.0.clone()),
    );
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(store.sessions.timeline_store());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::workspace_tools::install(
        &mut builder,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: home.0.join("command-output"),
        },
    );
    let agent = MinimalHost::start_with(&builder, |root, _| {
        root.provide_as::<HostPlatform>(Arc::new(platform))?;
        Ok(())
    })
    .await
    .unwrap();

    for preset in [PermissionPreset::WorkspaceWrite, PermissionPreset::ReadOnly] {
        let session = agent
            .create_session(
                SessionConfig {
                    cwd: work.to_string_lossy().into_owned(),
                    tools: Some(vec!["read".into()]),
                    permission_policy: PermissionPolicy {
                        preset,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Default::default(),
            )
            .await
            .unwrap();
        let stored = store
            .put(session.id(), "paste.txt", b"pasted for the model")
            .await
            .unwrap();
        assert!(!stored.path.starts_with(&work));
        let before = session
            .line("main")
            .map(|owner| owner.get::<PermissionState>())
            .unwrap()
            .unwrap();
        session
            .submit(
                format!("tool:read {}", serde_json::json!({"path": stored.path})),
                InputMode::Queue,
                "main",
            )
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        let history = chain_events(&session, "main", ..).await.unwrap();
        assert!(
            !history
                .iter()
                .any(|event| matches!(event.kind, EventKind::ApprovalRequest(_))),
            "{preset:?}"
        );
        let results: Vec<_> = history
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::ToolResult(data) => Some(data.results.clone()),
                _ => None,
            })
            .flatten()
            .map(|call| call.result)
            .collect();
        assert_eq!(results.len(), 1, "{preset:?}");
        assert_ne!(results[0].is_error, Some(true), "{:?}", results[0]);
        assert!(
            serde_json::to_string(&results[0].content)
                .unwrap()
                .contains("pasted for the model"),
            "{:?}",
            results[0]
        );
        assert_eq!(
            session
                .line("main")
                .map(|owner| owner.get::<PermissionState>())
                .unwrap()
                .unwrap(),
            before
        );
        session.close().await.unwrap();
    }
    agent.close().await.unwrap();
    store.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn path_import_is_immutable_bounded_and_session_owned() {
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("owner").await;
    store.session("other").await;
    let source = home.0.join("source.bin");
    let bytes = vec![0x5a; 16 * 1024 * 1024];
    std::fs::write(&source, &bytes).unwrap();
    let stored =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .import(
                "owner".into(),
                "file.bin".into(),
                source.to_string_lossy().into_owned(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
    assert_eq!(
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .size(
                "owner".into(),
                stored.file_id.clone(),
                CancellationToken::new()
            )
            .await
            .unwrap(),
        stored.bytes
    );
    let first =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .read(
                "owner".into(),
                stored.file_id.clone(),
                0,
                CancellationToken::new(),
            )
            .await
            .unwrap();
    assert_eq!(first, bytes[..64 * 1024]);
    assert_eq!(stored.bytes, bytes.len() as u64);
    std::fs::write(&source, b"changed source").unwrap();
    let mut received = Vec::new();
    loop {
        let block =
            AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
                .read(
                    "owner".into(),
                    stored.file_id.clone(),
                    received.len() as u64,
                    CancellationToken::new(),
                )
                .await
                .unwrap();
        assert!(
            block.len() <= 64 * 1024,
            "Each file read must fit the data-face budget"
        );
        if block.is_empty() {
            break;
        }
        received.extend(block);
    }
    assert_eq!(
        received, bytes,
        "Import preserves its accepted bytes after the source changes"
    );
    assert!(
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .read(
                "other".into(),
                stored.file_id.clone(),
                0,
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    std::fs::write(&source, vec![0; bytes.len() + 1]).unwrap();
    let failure =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .import(
                "owner".into(),
                "large.bin".into(),
                source.to_str().unwrap().into(),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
    assert_eq!(failure.code, SessionFileErrorCode::TooLarge);
    assert_eq!(home.entries(), vec![stored.file_id]);
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_materializes_user_and_tool_images_without_mutating_history() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use dim_agent_types::*;
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("owner").await;
    let bytes = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg==").unwrap();
    let stored =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .put(
                "owner".into(),
                "image.png".into(),
                bytes.clone(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
    let source = ImageSource {
        source_type: ImageSourceType::File,
        media_type: "image/png".into(),
        file_id: Some(stored.file_id.clone()),
        data: None,
        url: None,
    };
    let mut request = ModelRequest::new(
        "provider",
        "model",
        vec![Message {
            role: Role::User,
            content: MessageContent::Parts(vec![
                MessagePart::Image {
                    source: source.clone(),
                },
                MessagePart::ToolResult {
                    tool_use_id: "tool-1".into(),
                    content: ToolContent::Blocks(vec![
                        ToolContentBlock::Text {
                            text: "caption".into(),
                        },
                        ToolContentBlock::Image { source },
                    ]),
                    structured_content: None,
                    is_error: None,
                },
            ]),
            response_output: None,
        }],
    );
    request.metadata = Some(RequestMetadata {
        session_id: Some("owner".into()),
        ..Default::default()
    });
    let request = Arc::new(request);
    let original = serde_json::to_value(&request).unwrap();
    let rendered = dim_agent_capabilities::file_storage::session_files::materialize(
        &request,
        Some(&store.files),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let rendered = serde_json::to_value(rendered).unwrap();
    assert_eq!(serde_json::to_value(request).unwrap(), original);
    let parts = rendered["messages"][0]["content"].as_array().unwrap();
    for image in [&parts[0]["source"], &parts[1]["content"][1]["source"]] {
        assert_eq!(image["type"], "base64");
        assert_eq!(
            STANDARD.decode(image["data"].as_str().unwrap()).unwrap(),
            bytes
        );
        assert!(image.get("fileId").is_none());
    }
    assert_eq!(parts[1]["tool_use_id"], "tool-1");
    assert_eq!(parts[1]["content"][0]["text"], "caption");
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
    drop(store);
    let restored_parent = Home::new();
    let restored_home = Home(restored_parent.0.join("restored"));
    let archive = home.0.join("backup");
    dim_app_server::storage::backup_store(home.database(), archive.clone()).unwrap();
    let archived_image = archive
        .join("files")
        .join(&stored.file_id)
        .join("image.png");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [
            archive.join("files"),
            archive.join("files").join(&stored.file_id),
        ] {
            assert_eq!(
                std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }
    std::fs::write(&archived_image, b"corrupted").unwrap();
    assert!(
        dim_app_server::storage::restore_store(archive.clone(), restored_home.0.clone()).is_err()
    );
    assert!(
        !restored_home.0.exists(),
        "a damaged archive never publishes a store"
    );
    std::fs::write(&archived_image, &bytes).unwrap();
    dim_app_server::storage::restore_store(archive, restored_home.0.clone()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [
            restored_home.files(),
            restored_home.files().join(&stored.file_id),
        ] {
            assert_eq!(
                std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }
    let restored = Store::mount(&restored_home, true).await;
    let request: Arc<ModelRequest> = serde_json::from_value(original).unwrap();
    let recovered = dim_agent_capabilities::file_storage::session_files::materialize(
        &request,
        Some(&restored.files),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(recovered).unwrap(),
        rendered,
        "A closed native store and its owned files restore the same images in a new home"
    );
    restored.consumer.shutdown().await.unwrap();
    restored.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_upgrade_externalizes_retained_images_and_preserves_shared_ownership() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::json;
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("original").await;
    store.session("fork").await;
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
    drop(store);
    let connection = Connection::open(home.database()).unwrap();
    connection
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             DROP INDEX IF EXISTS timeline_history_anchors;
             DROP INDEX IF EXISTS timeline_events_by_kind;
             DROP INDEX IF EXISTS timeline_policy_turns;
             DROP TRIGGER IF EXISTS timeline_text_delete;
             DROP TABLE IF EXISTS timeline_text;
             DROP TABLE IF EXISTS timeline_text_fts;
             DROP TABLE IF EXISTS timeline_text_watermarks;
             DROP TABLE IF EXISTS timeline_output_ids;
             DROP TABLE IF EXISTS timeline_array_elements;
             DROP TABLE IF EXISTS timeline_content;
             DROP TABLE IF EXISTS timeline_snapshots;
             DROP TABLE IF EXISTS timeline_events;
             CREATE TABLE timeline_content (session_id TEXT NOT NULL, hash TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY (session_id, hash), FOREIGN KEY (session_id) REFERENCES agent_sessions(session_id));
             CREATE TABLE timeline_events (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), last_sequence INTEGER NOT NULL CHECK (last_sequence >= sequence), kind TEXT NOT NULL, body TEXT NOT NULL, event_id TEXT, context_render INTEGER NOT NULL DEFAULT 0, context_state INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (session_id, branch_id, sequence), FOREIGN KEY (session_id, branch_id) REFERENCES timeline_branches(session_id, branch_id));
             CREATE TABLE timeline_snapshots (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), interpreter TEXT NOT NULL, event_id TEXT NOT NULL, state TEXT NOT NULL, PRIMARY KEY (session_id, branch_id, interpreter, sequence), FOREIGN KEY (session_id, branch_id, sequence) REFERENCES timeline_events(session_id, branch_id, sequence));
             CREATE INDEX timeline_events_by_id ON timeline_events(session_id, event_id) WHERE event_id IS NOT NULL;
             CREATE INDEX timeline_events_branch_interrupts ON timeline_events(session_id, branch_id, sequence) WHERE kind = 'stop/interrupt' AND json_extract(body, '$.record.event.data.scope') = 'branch';
             CREATE INDEX timeline_events_requests ON timeline_events(session_id, branch_id, kind, coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')), sequence) WHERE coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')) IS NOT NULL;
             CREATE INDEX timeline_events_inputs ON timeline_events(session_id, branch_id, kind, json_extract(body,'$.record.event.data.input_id'), sequence) WHERE json_extract(body,'$.record.event.data.input_id') IS NOT NULL;
             CREATE INDEX timeline_events_users ON timeline_events(session_id, branch_id, kind, json_type(body,'$.record.event.data.user'), sequence) WHERE json_type(body,'$.record.event.data.user') IS NOT NULL;
             CREATE INDEX timeline_input_submissions ON timeline_events(session_id, branch_id, json_extract(body, '$.record.event.data.submission_id'), sequence) WHERE kind = 'input/message';
             CREATE INDEX timeline_events_turns ON timeline_events(session_id,branch_id,kind,coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')),sequence) WHERE coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')) IS NOT NULL;
             CREATE INDEX timeline_events_scopes ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.scope.kind'),json_extract(body,'$.record.event.data.scope.timeline'),json_extract(body,'$.record.event.data.scope.id'),json_extract(body,'$.record.event.data.status'),sequence) WHERE kind='context/scope';
             CREATE INDEX timeline_events_source_positions ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.epoch'),json_extract(body,'$.record.event.data.current.at.branch'),json_extract(body,'$.record.event.data.current.at.sequence'),sequence) WHERE kind='context-usage/recovered';
             CREATE INDEX timeline_events_context ON timeline_events(session_id, branch_id, sequence) WHERE context_render = 1 OR context_state = 1;
             CREATE INDEX timeline_events_positions ON timeline_events(session_id, branch_id, kind, sequence) WHERE kind IN ('turn/start', 'context/compaction-start', 'context/compaction');
             CREATE INDEX timeline_tool_use_starts ON timeline_events(session_id, json_extract(body, '$.record.event.data.request_id'), json_extract(body, '$.record.event.data.call_id')) WHERE branch_id = 'main' AND kind = 'step/tool-use-start';
             CREATE TABLE timeline_array_elements (session_id TEXT NOT NULL, array_id TEXT NOT NULL, element_index INTEGER NOT NULL CHECK(element_index >= 0), content_ref TEXT NOT NULL, array_length INTEGER, PRIMARY KEY(session_id, array_id, element_index), CHECK((element_index = 0 AND array_length IS NOT NULL AND array_length > 0) OR (element_index > 0 AND array_length IS NULL)));
             CREATE TABLE timeline_output_ids (session_id TEXT NOT NULL,event_id TEXT NOT NULL,branch_id TEXT NOT NULL,physical_sequence INTEGER NOT NULL CHECK(physical_sequence > 0),logical_sequence INTEGER NOT NULL CHECK(logical_sequence >= physical_sequence),PRIMARY KEY(session_id,event_id));
             CREATE INDEX timeline_output_ids_by_position ON timeline_output_ids(session_id,branch_id,physical_sequence,logical_sequence,event_id);
             CREATE TABLE timeline_text (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL, physical_sequence INTEGER NOT NULL, property TEXT NOT NULL, partition_key TEXT NOT NULL, UNIQUE(session_id, branch_id, sequence, property));
             CREATE INDEX timeline_text_partition ON timeline_text(session_id, branch_id, property, partition_key, sequence);
             CREATE VIRTUAL TABLE timeline_text_fts USING fts5(text, content='', contentless_delete=1, detail=none, tokenize='trigram case_sensitive 1');
             CREATE TRIGGER timeline_text_delete AFTER DELETE ON timeline_text BEGIN DELETE FROM timeline_text_fts WHERE rowid=old.id; END;
             CREATE TABLE timeline_text_tails (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, request_id TEXT NOT NULL, tail TEXT NOT NULL, PRIMARY KEY(session_id, branch_id, request_id));
             DROP INDEX session_catalog_by_workspace;
             DROP INDEX session_worktrees_origins;
             CREATE TEMP TABLE worktrees_before_v55 AS SELECT session_id, repository, root, subtree FROM session_worktrees;
             DROP TABLE session_worktrees;
             CREATE TABLE session_worktrees (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), repository TEXT NOT NULL, root TEXT NOT NULL, subtree TEXT NOT NULL, PRIMARY KEY (session_id, repository, root), FOREIGN KEY (repository, root) REFERENCES worktree_directories(repository, root));
             INSERT INTO session_worktrees SELECT session_id, repository, root, subtree FROM worktrees_before_v55;
             CREATE INDEX session_worktrees_by_directory ON session_worktrees(repository, root, session_id);
             DROP TABLE worktrees_before_v55;
             DROP TABLE provider_name_keys; DROP TABLE provider_names; DROP TABLE provider_model_state;
             DROP TABLE provider_bases; DROP TABLE provider_sources;
             DROP TABLE provider_models;
             DROP TABLE provider_catalog_revision;
             DROP TABLE provider_bundle;
             DROP INDEX IF EXISTS timeline_member_nodes_by_session;
             DROP TABLE IF EXISTS workspace_grants;
             PRAGMA legacy_alter_table=ON;
             ALTER TABLE session_grants RENAME TO session_grants_v66;
             CREATE TABLE session_grants (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), PRIMARY KEY (session_id, path));
             INSERT INTO session_grants SELECT session_id, path, kind, mode FROM session_grants_v66;
             DROP TABLE session_grants_v66;
             DROP INDEX IF EXISTS agent_sessions_by_leader;
             ALTER TABLE agent_sessions RENAME TO agent_sessions_v68;
             CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')));
             INSERT INTO agent_sessions SELECT session_id, config, created_at_ms, leader_session_id, origin FROM agent_sessions_v68;
             DROP TABLE agent_sessions_v68;
             CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
             PRAGMA legacy_alter_table=OFF;
             DROP TABLE IF EXISTS session_launch_keys; DROP TABLE plugin_records; DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 49));
             INSERT INTO agent_store_format VALUES(49);
             PRAGMA foreign_keys=ON;",
        )
        .unwrap();
    let bytes = b"accepted historical image bytes";
    for session in ["original", "fork"] {
        connection
            .execute(
                "UPDATE timeline_branches SET sequence=1 WHERE session_id=?1 AND branch_id='main'",
                [session],
            )
            .unwrap();
        let body = json!({"encoding":"event","record":{"event":{
            "id":"legacy","sequence":1,"create_at":100,"type":"input","name":"message",
            "data":{"user":{"content":[
                {"type":"image","source":{"type":"base64","mediaType":"image/png","data":STANDARD.encode(bytes)}},
                {"type":"image","source":{"type":"url","mediaType":"image/png","url":"https://example.invalid/old.png"}}
            ]}}
        },"refs":null,"trace":null,"batch_end":1}});
        connection
            .execute(
                "INSERT INTO timeline_events VALUES(?1,'main',1,1,'input/message',?2,'legacy',1,1)",
                rusqlite::params![session, body.to_string()],
            )
            .unwrap();
    }
    drop(connection);
    dim_app_server::storage::migrate_store(home.database()).unwrap();
    let store = Store::mount(&home, true).await;
    let connection = Connection::open(home.database()).unwrap();
    let mut identity = None;
    for session in ["original", "fork"] {
        let body: String = connection
            .query_row(
                "SELECT body FROM timeline_events WHERE session_id=?1",
                [session],
                |row| row.get(0),
            )
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let content = &value["record"]["event"]["data"]["user"]["content"];
        assert_eq!(content[0]["source"]["type"], "file");
        assert!(content[0]["source"].get("data").is_none());
        assert_eq!(content[1]["type"], "text");
        let file = content[0]["source"]["fileId"].as_str().unwrap().to_owned();
        if let Some(previous) = &identity {
            assert_eq!(previous, &file);
        }
        identity = Some(file.clone());
        assert_eq!(
            AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
                .read(session.into(), file, 0, CancellationToken::new())
                .await
                .unwrap(),
            bytes
        );
    }
    assert_eq!(home.entries().len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [home.files(), home.files().join(identity.unwrap())] {
            assert_eq!(
                std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }
    drop(connection);
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_file_budget_rejects_combined_user_and_tool_images() {
    use dim_agent_types::*;
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("owner").await;
    let stored = store
        .put("owner", "large.png", &vec![0; 16 * 1024 * 1024])
        .await
        .unwrap();
    let source = ImageSource {
        source_type: ImageSourceType::File,
        media_type: "image/png".into(),
        data: None,
        url: None,
        file_id: Some(stored.file_id),
    };
    let mut request = ModelRequest::new(
        "provider",
        "model",
        vec![Message {
            role: Role::User,
            content: MessageContent::Parts(vec![
                MessagePart::Image {
                    source: source.clone(),
                },
                MessagePart::ToolResult {
                    tool_use_id: "tool".into(),
                    content: ToolContent::Blocks(vec![ToolContentBlock::Image { source }]),
                    structured_content: None,
                    is_error: None,
                },
            ]),
            response_output: None,
        }],
    );
    request.metadata = Some(RequestMetadata {
        session_id: Some("owner".into()),
        ..Default::default()
    });
    let request = Arc::new(request);
    let failure = dim_agent_capabilities::file_storage::session_files::materialize(
        &request,
        Some(&store.files),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(failure.to_string().contains("32 MiB"));
    assert!(!serde_json::to_string(&request).unwrap().contains("base64"));
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn materialize_leaves_a_lost_historical_image_as_placeholder_text() {
    use dim_agent_types::*;
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("owner").await;
    let stored =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .put(
                "owner".into(),
                "image.png".into(),
                b"stored bytes".to_vec(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
    let source = ImageSource {
        source_type: ImageSourceType::File,
        media_type: "image/png".into(),
        file_id: Some(stored.file_id.clone()),
        data: None,
        url: None,
    };
    let mut request = ModelRequest::new(
        "provider",
        "model",
        vec![
            Message {
                role: Role::User,
                content: MessageContent::Parts(vec![
                    MessagePart::Image {
                        source: source.clone(),
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "tool".into(),
                        content: ToolContent::Blocks(vec![
                            ToolContentBlock::Text {
                                text: "caption".into(),
                            },
                            ToolContentBlock::Image { source },
                        ]),
                        structured_content: None,
                        is_error: None,
                    },
                ]),
                response_output: None,
            },
            Message {
                role: Role::User,
                content: MessageContent::Parts(vec![MessagePart::Text {
                    provider_metadata: None,
                    text: "operator text".into(),
                    start_time: None,
                    end_time: None,
                }]),
                response_output: None,
            },
        ],
    );
    request.metadata = Some(RequestMetadata {
        session_id: Some("owner".into()),
        turn_input: Some(TurnInput::Operator(1)),
        ..Default::default()
    });
    let request = Arc::new(request);
    std::fs::remove_dir_all(stored.path.parent().unwrap()).unwrap();
    let rendered = dim_agent_capabilities::file_storage::session_files::materialize(
        &request,
        Some(&store.files),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let MessageContent::Parts(parts) = &rendered.messages[0].content else {
        panic!("the historical message keeps parts")
    };
    match &parts[0] {
        MessagePart::Text { text, .. } => {
            assert_eq!(
                text,
                dim_agent_capabilities::file_storage::images::MISSING_STORED_FILE
            )
        }
        part => panic!("the lost image became {part:?}"),
    }
    let MessagePart::ToolResult {
        content: ToolContent::Blocks(blocks),
        ..
    } = &parts[1]
    else {
        panic!("the tool result keeps blocks")
    };
    match &blocks[0] {
        ToolContentBlock::Text { text } => assert_eq!(text, "caption"),
        block => panic!("{block:?}"),
    }
    match &blocks[1] {
        ToolContentBlock::Text { text } => {
            assert_eq!(
                text,
                dim_agent_capabilities::file_storage::images::MISSING_STORED_FILE
            )
        }
        block => panic!("the lost tool image became {block:?}"),
    }
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn materialize_fails_a_lost_current_input_image_naming_the_attachment() {
    use dim_agent_types::*;
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("owner").await;
    let stored =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .put(
                "owner".into(),
                "image.png".into(),
                b"stored bytes".to_vec(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
    let mut request = ModelRequest::new(
        "provider",
        "model",
        vec![Message {
            role: Role::User,
            content: MessageContent::Parts(vec![MessagePart::Image {
                source: ImageSource {
                    source_type: ImageSourceType::File,
                    media_type: "image/png".into(),
                    file_id: Some(stored.file_id.clone()),
                    data: None,
                    url: None,
                },
            }]),
            response_output: None,
        }],
    );
    request.metadata = Some(RequestMetadata {
        session_id: Some("owner".into()),
        turn_input: Some(TurnInput::Operator(0)),
        ..Default::default()
    });
    let request = Arc::new(request);
    std::fs::remove_dir_all(stored.path.parent().unwrap()).unwrap();
    let failure = dim_agent_capabilities::file_storage::session_files::materialize(
        &request,
        Some(&store.files),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(
        failure.to_string().contains(&stored.file_id),
        "the failure names the attachment: {failure}"
    );
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn restore_upgrades_pre_upgrade_v65_backup_with_history_and_owned_files() {
    use dim_agent_runtime::{StoredEvent, TimelineKey, testing::store_events};
    use dim_agent_types::{AgentEvent, ApprovalDecision, ApprovalRespondData, EventKind};
    use dim_app_server::storage::{STORE_FORMAT, SqliteStorage, SqliteTimelineStore};
    use sha2::{Digest, Sha256};

    async fn append_one(store: &Arc<SqliteTimelineStore>, key: TimelineKey, record: StoredEvent) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        store
            .append(
                key,
                vec![record],
                Box::new(move |result| {
                    let _ = sender.send(result);
                }),
            )
            .unwrap();
        receiver.await.unwrap().unwrap();
    }
    let digest_of = |path: &std::path::Path| -> (u64, String) {
        let bytes = std::fs::read(path).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        (bytes.len() as u64, sha)
    };
    let rewrite_archive_format = |archive: &std::path::Path,
                                  db_version: u32,
                                  manifest_version: u32| {
        let db_path = archive.join("database.sqlite");
        let conn = Connection::open(&db_path).unwrap();
        let grant_downgrade = if (62..67).contains(&db_version) {
            "PRAGMA legacy_alter_table=ON;
             DROP TABLE IF EXISTS workspace_grants;
             ALTER TABLE session_grants RENAME TO session_grants_v67;
             CREATE TABLE session_grants (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), PRIMARY KEY (session_id, path));
             INSERT INTO session_grants SELECT session_id, path, kind, mode FROM session_grants_v67;
             DROP TABLE session_grants_v67;
             PRAGMA legacy_alter_table=OFF;"
        } else {
            ""
        };
        if db_version < 76 {
            conn.execute_batch("DROP TABLE plugin_records").unwrap();
        }
        let archive_downgrade = if (62..69).contains(&db_version) {
            "PRAGMA foreign_keys=OFF;
             PRAGMA legacy_alter_table=ON;
             DROP INDEX IF EXISTS agent_sessions_by_leader;
             ALTER TABLE agent_sessions RENAME TO agent_sessions_v68;
             CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')));
             INSERT INTO agent_sessions SELECT session_id, config, created_at_ms, leader_session_id, origin FROM agent_sessions_v68;
             DROP TABLE agent_sessions_v68;
             CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
             PRAGMA legacy_alter_table=OFF;
             PRAGMA foreign_keys=ON;"
        } else {
            ""
        };
        conn.execute_batch(&format!(
            "{grant_downgrade}
             {archive_downgrade}
             DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {db_version}));
             INSERT INTO agent_store_format VALUES ({db_version});"
        ))
        .unwrap();
        drop(conn);
        let (bytes, sha256) = digest_of(&db_path);
        let manifest_path = archive.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["store_format"] = serde_json::json!(manifest_version);
        manifest["database"]["bytes"] = serde_json::json!(bytes);
        manifest["database"]["sha256"] = serde_json::json!(sha256);
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    };

    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("legacy-backup").await;
    let payload = b"\x89PNG\r\n\x1a\nlegacy-owned-file-payload".to_vec();
    let stored = store
        .put("legacy-backup", "evidence.png", &payload)
        .await
        .unwrap();
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
    drop(store);

    let legacy = ApprovalRespondData {
        approval_id: "approval-legacy-backup".into(),
        decision: ApprovalDecision::Deny,
        reason: None,
    };
    let key = TimelineKey {
        session_id: "legacy-backup".into(),
        branch_id: "main".into(),
    };
    let db = SqliteStorage::open(home.database()).unwrap();
    let timeline_store = SqliteTimelineStore::new(db.clone());
    append_one(
        &timeline_store,
        key.clone(),
        StoredEvent {
            event: Arc::new(AgentEvent {
                id: "evt-legacy-backup".into(),
                sequence: 1,
                create_at: 1,
                tags: None,
                parent_call_id: None,
                kind: EventKind::ApprovalRespond(legacy.clone()),
            }),
            trace: None,
            batch_end: 1,
        },
    )
    .await;
    timeline_store.close().await.unwrap();
    db.close().await.unwrap();

    let archive = home.0.join("v65-archive");
    dim_app_server::storage::backup_store(home.database(), archive.clone()).unwrap();
    rewrite_archive_format(&archive, 65, 65);

    let archive_manifest_before = std::fs::read(archive.join("manifest.json")).unwrap();
    let archive_db_before = std::fs::read(archive.join("database.sqlite")).unwrap();
    let archive_file_path = archive
        .join("files")
        .join(&stored.file_id)
        .join("evidence.png");
    let archive_file_before = std::fs::read(&archive_file_path).unwrap();

    let restored_parent = Home::new();
    let restored_home = Home(restored_parent.0.join("restored"));
    dim_app_server::storage::restore_store(archive.clone(), restored_home.0.clone()).unwrap();

    assert_eq!(
        std::fs::read(archive.join("manifest.json")).unwrap(),
        archive_manifest_before,
        "restore must not modify archive manifest"
    );
    assert_eq!(
        std::fs::read(archive.join("database.sqlite")).unwrap(),
        archive_db_before,
        "restore must not modify archive database"
    );
    assert_eq!(
        std::fs::read(&archive_file_path).unwrap(),
        archive_file_before,
        "restore must not modify archived owned files"
    );

    let restored = Store::mount(&restored_home, true).await;
    let upgraded_marker: i64 = Connection::open(restored_home.database())
        .unwrap()
        .query_row("SELECT version FROM agent_store_format", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(
        upgraded_marker,
        i64::from(STORE_FORMAT),
        "opening a restored v65 archive must upgrade the store marker in place"
    );
    let read_file =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*restored.files)
            .read(
                "legacy-backup".into(),
                stored.file_id.clone(),
                0,
                CancellationToken::new(),
            )
            .await
            .unwrap();
    assert_eq!(read_file, payload);
    restored.consumer.shutdown().await.unwrap();
    restored.root.shutdown().await.unwrap();
    drop(restored);

    let with_reason = ApprovalRespondData {
        approval_id: "approval-after-restore".into(),
        decision: ApprovalDecision::Deny,
        reason: Some("use pnpm instead".into()),
    };
    let upgraded_db = SqliteStorage::open(restored_home.database()).unwrap();
    let upgraded_store = SqliteTimelineStore::new(upgraded_db.clone());
    let restored_events = store_events(upgraded_store.as_ref(), &key, 1..=1)
        .await
        .unwrap();
    assert_eq!(
        restored_events[0].kind,
        EventKind::ApprovalRespond(legacy.clone())
    );
    append_one(
        &upgraded_store,
        key.clone(),
        StoredEvent {
            event: Arc::new(AgentEvent {
                id: "evt-after-restore".into(),
                sequence: 2,
                create_at: 2,
                tags: None,
                parent_call_id: None,
                kind: EventKind::ApprovalRespond(with_reason.clone()),
            }),
            trace: None,
            batch_end: 2,
        },
    )
    .await;
    upgraded_store.close().await.unwrap();
    upgraded_db.close().await.unwrap();

    let reopened_db = SqliteStorage::open(restored_home.database()).unwrap();
    let reopened_store = SqliteTimelineStore::new(reopened_db.clone());
    let rows = store_events(reopened_store.as_ref(), &key, 1..=2)
        .await
        .unwrap();
    assert_eq!(rows[0].kind, EventKind::ApprovalRespond(legacy));
    assert_eq!(rows[1].kind, EventKind::ApprovalRespond(with_reason));
    reopened_store.close().await.unwrap();
    reopened_db.close().await.unwrap();

    let mismatch_manifest_higher = home.0.join("mismatch-higher");
    dim_app_server::storage::backup_store(home.database(), mismatch_manifest_higher.clone())
        .unwrap();
    rewrite_archive_format(&mismatch_manifest_higher, 65, STORE_FORMAT);
    let rejected_dest = restored_parent.0.join("rejected-mismatch-higher");
    assert!(
        dim_app_server::storage::restore_store(mismatch_manifest_higher, rejected_dest.clone())
            .is_err(),
        "manifest claiming current format for a v65 database must fail"
    );
    assert!(!rejected_dest.exists());

    let mismatch_manifest_lower = home.0.join("mismatch-lower");
    dim_app_server::storage::backup_store(home.database(), mismatch_manifest_lower.clone())
        .unwrap();
    rewrite_archive_format(&mismatch_manifest_lower, STORE_FORMAT, 65);
    let rejected_dest = restored_parent.0.join("rejected-mismatch-lower");
    assert!(
        dim_app_server::storage::restore_store(mismatch_manifest_lower, rejected_dest.clone())
            .is_err(),
        "manifest claiming v65 for a current-format database must fail"
    );
    assert!(!rejected_dest.exists());

    let future_archive = home.0.join("future-archive");
    dim_app_server::storage::backup_store(home.database(), future_archive.clone()).unwrap();
    rewrite_archive_format(&future_archive, STORE_FORMAT + 1, STORE_FORMAT + 1);
    let rejected_dest = restored_parent.0.join("rejected-future");
    let future_err =
        dim_app_server::storage::restore_store(future_archive, rejected_dest.clone()).unwrap_err();
    assert!(
        future_err
            .to_string()
            .contains("Unsupported file backup format"),
        "{future_err}"
    );
    assert!(!rejected_dest.exists());

    let unsupported_old = home.0.join("unsupported-old");
    dim_app_server::storage::backup_store(home.database(), unsupported_old.clone()).unwrap();
    rewrite_archive_format(&unsupported_old, 14, 14);
    let rejected_dest = restored_parent.0.join("rejected-old");
    let old_err =
        dim_app_server::storage::restore_store(unsupported_old, rejected_dest.clone()).unwrap_err();
    assert!(
        old_err
            .to_string()
            .contains("Unsupported file backup format"),
        "{old_err}"
    );
    assert!(!rejected_dest.exists());
}

#[tokio::test]
async fn restore_upgrades_main_v66_backup_keeping_grants_denial_reason_and_independent_kinds() {
    use dim_agent_runtime::{StoredEvent, TimelineKey, testing::store_events};
    use dim_agent_types::{
        AgentEvent, ApprovalDecision, ApprovalRespondData, EventKind,
        grant::{GrantKind, GrantMode, SessionGrant},
    };
    use dim_app_server::storage::{STORE_FORMAT, SqliteStorage, SqliteTimelineStore};
    use sha2::{Digest, Sha256};

    async fn append_one(store: &Arc<SqliteTimelineStore>, key: TimelineKey, record: StoredEvent) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        store
            .append(
                key,
                vec![record],
                Box::new(move |result| {
                    let _ = sender.send(result);
                }),
            )
            .unwrap();
        receiver.await.unwrap().unwrap();
    }

    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("v66-backup").await;
    let payload = b"\x89PNG\r\n\x1a\nv66-owned-file-payload".to_vec();
    let stored = store
        .put("v66-backup", "evidence.png", &payload)
        .await
        .unwrap();
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
    drop(store);

    let denial = ApprovalRespondData {
        approval_id: "approval-v66-backup".into(),
        decision: ApprovalDecision::Deny,
        reason: Some("blocked by operator".into()),
    };
    let key = TimelineKey {
        session_id: "v66-backup".into(),
        branch_id: "main".into(),
    };
    let existing_path = home.0.join("existing-v66-file");
    let shared_path = home.0.join("shared-v67-path");
    let workspace = home.0.join("workspace-v67");

    let db = SqliteStorage::open(home.database()).unwrap();
    let sessions =
        dim_app_server::storage::SessionStore::new(db.clone(), rutis::Ctx::root().unwrap(), 0);
    let timeline_store = SqliteTimelineStore::new(db.clone());
    append_one(
        &timeline_store,
        key.clone(),
        StoredEvent {
            event: Arc::new(AgentEvent {
                id: "evt-v66-backup".into(),
                sequence: 1,
                create_at: 1,
                tags: None,
                parent_call_id: None,
                kind: EventKind::ApprovalRespond(denial.clone()),
            }),
            trace: None,
            batch_end: 1,
        },
    )
    .await;
    sessions
        .add_grant(
            "v66-backup",
            existing_path.clone(),
            GrantKind::File,
            GrantMode::Read,
        )
        .await
        .unwrap();
    drop(sessions);
    timeline_store.close().await.unwrap();
    db.close().await.unwrap();

    let archive = home.0.join("v66-archive");
    dim_app_server::storage::backup_store(home.database(), archive.clone()).unwrap();
    {
        let db_path = archive.join("database.sqlite");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys=OFF;
             PRAGMA legacy_alter_table=ON;
             DROP TABLE workspace_grants;
             ALTER TABLE session_grants RENAME TO session_grants_v67;
             CREATE TABLE session_grants (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), PRIMARY KEY (session_id, path));
             INSERT INTO session_grants SELECT session_id, path, kind, mode FROM session_grants_v67;
             DROP TABLE session_grants_v67;
             DROP INDEX IF EXISTS agent_sessions_by_leader;
             ALTER TABLE agent_sessions RENAME TO agent_sessions_v68;
             CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')));
             INSERT INTO agent_sessions SELECT session_id, config, created_at_ms, leader_session_id, origin FROM agent_sessions_v68;
             DROP TABLE agent_sessions_v68;
             CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
             PRAGMA legacy_alter_table=OFF;
             DROP TABLE plugin_records; DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 66));
             INSERT INTO agent_store_format VALUES (66);
             PRAGMA foreign_keys=ON;",
        )
        .unwrap();
        drop(conn);
        let bytes = std::fs::read(&db_path).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let manifest_path = archive.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["store_format"] = serde_json::json!(66);
        manifest["database"]["bytes"] = serde_json::json!(bytes.len() as u64);
        manifest["database"]["sha256"] = serde_json::json!(sha);
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }

    let archive_manifest_before = std::fs::read(archive.join("manifest.json")).unwrap();
    let archive_db_before = std::fs::read(archive.join("database.sqlite")).unwrap();

    let restored_parent = Home::new();
    let restored_home = Home(restored_parent.0.join("restored-v66"));
    dim_app_server::storage::restore_store(archive.clone(), restored_home.0.clone()).unwrap();
    assert_eq!(
        std::fs::read(archive.join("manifest.json")).unwrap(),
        archive_manifest_before
    );
    assert_eq!(
        std::fs::read(archive.join("database.sqlite")).unwrap(),
        archive_db_before
    );

    let restored = Store::mount(&restored_home, true).await;
    let upgraded_marker: i64 = Connection::open(restored_home.database())
        .unwrap()
        .query_row("SELECT version FROM agent_store_format", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(upgraded_marker, i64::from(STORE_FORMAT));
    let read_file =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*restored.files)
            .read(
                "v66-backup".into(),
                stored.file_id.clone(),
                0,
                CancellationToken::new(),
            )
            .await
            .unwrap();
    assert_eq!(read_file, payload);
    restored.consumer.shutdown().await.unwrap();
    restored.root.shutdown().await.unwrap();
    drop(restored);

    let upgraded_db = SqliteStorage::open(restored_home.database()).unwrap();
    let upgraded_sessions = dim_app_server::storage::SessionStore::new(
        upgraded_db.clone(),
        rutis::Ctx::root().unwrap(),
        0,
    );
    let upgraded_store = SqliteTimelineStore::new(upgraded_db.clone());
    let rows = store_events(upgraded_store.as_ref(), &key, 1..=1)
        .await
        .unwrap();
    assert_eq!(rows[0].kind, EventKind::ApprovalRespond(denial.clone()));
    assert_eq!(
        upgraded_sessions.grants("v66-backup").await.unwrap(),
        vec![SessionGrant {
            path: existing_path.clone(),
            kind: GrantKind::File,
            mode: GrantMode::Read,
        }]
    );
    upgraded_sessions
        .add_grant(
            "v66-backup",
            shared_path.clone(),
            GrantKind::File,
            GrantMode::Write,
        )
        .await
        .unwrap();
    upgraded_sessions
        .add_grant(
            "v66-backup",
            shared_path.clone(),
            GrantKind::Dir,
            GrantMode::Read,
        )
        .await
        .unwrap();
    upgraded_sessions
        .add_workspace_grant(
            workspace.clone(),
            shared_path.clone(),
            GrantKind::File,
            GrantMode::Read,
        )
        .await
        .unwrap();
    upgraded_sessions
        .add_workspace_grant(
            workspace.clone(),
            shared_path.clone(),
            GrantKind::Dir,
            GrantMode::Write,
        )
        .await
        .unwrap();
    drop(upgraded_sessions);
    upgraded_store.close().await.unwrap();
    upgraded_db.close().await.unwrap();

    let reopened_db = SqliteStorage::open(restored_home.database()).unwrap();
    let reopened_sessions = dim_app_server::storage::SessionStore::new(
        reopened_db.clone(),
        rutis::Ctx::root().unwrap(),
        0,
    );
    let reopened_store = SqliteTimelineStore::new(reopened_db.clone());
    let rows = store_events(reopened_store.as_ref(), &key, 1..=1)
        .await
        .unwrap();
    assert_eq!(rows[0].kind, EventKind::ApprovalRespond(denial));
    let grants = reopened_sessions.grants("v66-backup").await.unwrap();
    assert_eq!(grants.len(), 3);
    assert!(grants.contains(&SessionGrant {
        path: existing_path,
        kind: GrantKind::File,
        mode: GrantMode::Read,
    }));
    assert!(grants.contains(&SessionGrant {
        path: shared_path.clone(),
        kind: GrantKind::File,
        mode: GrantMode::Write,
    }));
    assert!(grants.contains(&SessionGrant {
        path: shared_path.clone(),
        kind: GrantKind::Dir,
        mode: GrantMode::Read,
    }));
    let ws_grants = reopened_sessions
        .workspace_grants(Some(workspace))
        .await
        .unwrap();
    assert_eq!(ws_grants.len(), 2);
    drop(reopened_sessions);
    reopened_store.close().await.unwrap();
    reopened_db.close().await.unwrap();
}

#[tokio::test]
async fn restore_upgrades_v68_and_v69_backups_with_agent_and_session_skill_selections() {
    use dim_agent_types::AgentProfile;
    use dim_app_server::storage::{STORE_FORMAT, SqliteStorage, backup_store, restore_store};
    use sha2::{Digest, Sha256};

    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("v68-selected").await;
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
    drop(store);

    let selected = AgentProfile {
        name: "selected".into(),
        description: "selected Agent".into(),
        system_prompt: String::new(),
        tools: Some(vec![]),
        skills: Some(vec!["docs-style".into()]),
        model: None,
    };
    let empty = AgentProfile {
        name: "empty".into(),
        description: "empty Agent".into(),
        system_prompt: String::new(),
        tools: Some(vec![]),
        skills: Some(vec![]),
        model: None,
    };
    let selected_config = SessionConfig {
        cwd: "/tmp/selected".into(),
        skills: Some(vec!["docs-style".into()]),
        ..SessionConfig::default()
    };
    let empty_config = SessionConfig {
        cwd: "/tmp/empty".into(),
        skills: Some(vec![]),
        ..SessionConfig::default()
    };
    {
        let connection = Connection::open(home.database()).unwrap();
        connection
            .execute(
                "INSERT INTO agents(agent_id, profile, is_default) VALUES ('selected', ?1, 0)",
                [serde_json::to_string(&selected).unwrap()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO agents(agent_id, profile, is_default) VALUES ('empty', ?1, 0)",
                [serde_json::to_string(&empty).unwrap()],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE agent_sessions SET config=?1 WHERE session_id='v68-selected'",
                [serde_json::to_string(&selected_config).unwrap()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO agent_sessions(session_id, config, created_at_ms, origin) VALUES ('v68-empty', ?1, 1, 'client')",
                [serde_json::to_string(&empty_config).unwrap()],
            )
            .unwrap();
        for (session, agent) in [("v68-selected", "selected"), ("v68-empty", "empty")] {
            connection
                .execute(
                    "INSERT INTO session_owners(session_id, agent_id, protocol_version) VALUES (?1, ?2, 4)",
                    rusqlite::params![session, agent],
                )
                .unwrap();
        }
    }

    let archive = home.0.join("v68-archive");
    backup_store(home.database(), archive.clone()).unwrap();
    {
        let db_path = archive.join("database.sqlite");
        let connection = Connection::open(&db_path).unwrap();
        connection
            .execute_batch(
                "PRAGMA foreign_keys=OFF;
                 PRAGMA legacy_alter_table=ON;
                 DROP INDEX IF EXISTS agent_sessions_by_leader;
                 ALTER TABLE agent_sessions RENAME TO agent_sessions_v70;
                 CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')));
                 INSERT INTO agent_sessions SELECT session_id, config, created_at_ms, leader_session_id, origin FROM agent_sessions_v70;
                 DROP TABLE agent_sessions_v70;
                 CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
                 PRAGMA legacy_alter_table=OFF;
                 DROP TABLE plugin_records; DROP TABLE agent_store_format;
                 CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 68));
                 INSERT INTO agent_store_format VALUES (68);
                 PRAGMA foreign_keys=ON;",
            )
            .unwrap();
        drop(connection);
        let bytes = std::fs::read(&db_path).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let manifest_path = archive.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["store_format"] = serde_json::json!(68);
        manifest["database"]["bytes"] = serde_json::json!(bytes.len() as u64);
        manifest["database"]["sha256"] = serde_json::json!(sha);
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }

    let archive_manifest_before = std::fs::read(archive.join("manifest.json")).unwrap();
    let archive_db_before = std::fs::read(archive.join("database.sqlite")).unwrap();
    let restored_parent = Home::new();
    let restored_home = Home(restored_parent.0.join("restored-v68"));
    restore_store(archive.clone(), restored_home.0.clone()).unwrap();
    assert_eq!(
        std::fs::read(archive.join("manifest.json")).unwrap(),
        archive_manifest_before
    );
    assert_eq!(
        std::fs::read(archive.join("database.sqlite")).unwrap(),
        archive_db_before
    );

    let restored = Store::mount(&restored_home, true).await;
    let marker: i64 = Connection::open(restored_home.database())
        .unwrap()
        .query_row("SELECT version FROM agent_store_format", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        marker >= 70,
        "the v68 backup upgrade must write at least v70: {marker}"
    );
    assert_eq!(marker, i64::from(STORE_FORMAT));
    restored.consumer.shutdown().await.unwrap();
    restored.root.shutdown().await.unwrap();
    drop(restored);

    let upgraded = SqliteStorage::open(restored_home.database()).unwrap();
    upgraded.close().await.unwrap();
    let connection = Connection::open(restored_home.database()).unwrap();
    let profile = |id: &str| {
        let text: String = connection
            .query_row(
                "SELECT profile FROM agents WHERE agent_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str::<AgentProfile>(&text).unwrap()
    };
    let config = |id: &str| {
        let text: String = connection
            .query_row(
                "SELECT config FROM agent_sessions WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str::<SessionConfig>(&text).unwrap()
    };
    assert_eq!(profile("selected").skills, selected.skills);
    assert_eq!(profile("empty").skills, empty.skills);
    assert_eq!(config("v68-selected").skills, selected_config.skills);
    assert_eq!(config("v68-empty").skills, empty_config.skills);

    Connection::open(home.database())
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET archived_at_ms=1700000000000 WHERE session_id='v68-selected'",
            [],
        )
        .unwrap();
    let archive_v69 = home.0.join("v69-archive");
    backup_store(home.database(), archive_v69.clone()).unwrap();
    {
        let db_path = archive_v69.join("database.sqlite");
        let connection = Connection::open(&db_path).unwrap();
        connection
            .execute_batch(
                "DROP TABLE plugin_records; DROP TABLE agent_store_format;
                 CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 69));
                 INSERT INTO agent_store_format VALUES (69);",
            )
            .unwrap();
        drop(connection);
        let bytes = std::fs::read(&db_path).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let manifest_path = archive_v69.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["store_format"] = serde_json::json!(69);
        manifest["database"]["bytes"] = serde_json::json!(bytes.len() as u64);
        manifest["database"]["sha256"] = serde_json::json!(sha);
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }
    let restored_parent_v69 = Home::new();
    let restored_home_v69 = Home(restored_parent_v69.0.join("restored-v69"));
    restore_store(archive_v69, restored_home_v69.0.clone()).unwrap();
    let restored_v69 = Store::mount(&restored_home_v69, true).await;
    let marker_v69: i64 = Connection::open(restored_home_v69.database())
        .unwrap()
        .query_row("SELECT version FROM agent_store_format", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        marker_v69 >= 70,
        "the v69 backup upgrade must write at least v70: {marker_v69}"
    );
    assert_eq!(marker_v69, i64::from(STORE_FORMAT));
    restored_v69.consumer.shutdown().await.unwrap();
    restored_v69.root.shutdown().await.unwrap();
    drop(restored_v69);
    let upgraded_v69 = SqliteStorage::open(restored_home_v69.database()).unwrap();
    upgraded_v69.close().await.unwrap();
    let connection_v69 = Connection::open(restored_home_v69.database()).unwrap();
    let profile_text: String = connection_v69
        .query_row(
            "SELECT profile FROM agents WHERE agent_id='selected'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let config_text: String = connection_v69
        .query_row(
            "SELECT config FROM agent_sessions WHERE session_id='v68-selected'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let archived_at: Option<i64> = connection_v69
        .query_row(
            "SELECT archived_at_ms FROM agent_sessions WHERE session_id='v68-selected'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let profile_v69: AgentProfile = serde_json::from_str(&profile_text).unwrap();
    let config_v69: SessionConfig = serde_json::from_str(&config_text).unwrap();
    assert_eq!(profile_v69.skills, selected.skills);
    assert_eq!(config_v69.skills, selected_config.skills);
    assert_eq!(archived_at, Some(1_700_000_000_000));
}

#[tokio::test]
async fn restore_upgrades_v67_backup_and_persists_auto_review_facts() {
    use dim_agent_runtime::{StoredEvent, TimelineKey, testing::store_events};
    use dim_agent_types::{
        AgentEvent, EventKind, ExtensionEvent, InputMessageData, PermissionChangedData,
        PermissionPolicy, PermissionPreset,
    };
    use dim_app_server::storage::{STORE_FORMAT, SqliteStorage, SqliteTimelineStore};
    use sha2::{Digest, Sha256};

    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("v67-backup").await;
    let payload = b"\x89PNG\r\n\x1a\nv67-owned-file-payload".to_vec();
    let stored = store
        .put("v67-backup", "evidence.png", &payload)
        .await
        .unwrap();
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
    drop(store);

    let key = TimelineKey {
        session_id: "v67-backup".into(),
        branch_id: "main".into(),
    };
    let legacy_input = InputMessageData::text("v67 prompt", None);
    let db = SqliteStorage::open(home.database()).unwrap();
    let timeline_store = SqliteTimelineStore::new(db.clone());
    let (sender, receiver) = tokio::sync::oneshot::channel();
    timeline_store
        .append(
            key.clone(),
            vec![StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "evt-v67-legacy".into(),
                    sequence: 1,
                    create_at: 1000,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::InputMessage(legacy_input.clone()),
                }),
                batch_end: 1,
                trace: None,
            }],
            Box::new(move |result| {
                let _ = sender.send(result);
            }),
        )
        .unwrap();
    receiver.await.unwrap().unwrap();
    timeline_store.close().await.unwrap();
    db.close().await.unwrap();

    let archive = home.0.join("v67-archive");
    dim_app_server::storage::backup_store(home.database(), archive.clone()).unwrap();
    {
        let db_path = archive.join("database.sqlite");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys=OFF;
             PRAGMA legacy_alter_table=ON;
             DROP INDEX IF EXISTS agent_sessions_by_leader;
             ALTER TABLE agent_sessions RENAME TO agent_sessions_v68;
             CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')));
             INSERT INTO agent_sessions SELECT session_id, config, created_at_ms, leader_session_id, origin FROM agent_sessions_v68;
             DROP TABLE agent_sessions_v68;
             CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
             PRAGMA legacy_alter_table=OFF;
             DROP TABLE plugin_records; DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 67));
             INSERT INTO agent_store_format VALUES (67);
             PRAGMA foreign_keys=ON;",
        )
        .unwrap();
        drop(conn);
        let bytes = std::fs::read(&db_path).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let manifest_path = archive.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["store_format"] = serde_json::json!(67);
        manifest["database"]["bytes"] = serde_json::json!(bytes.len() as u64);
        manifest["database"]["sha256"] = serde_json::json!(sha);
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }

    let archive_manifest_before = std::fs::read(archive.join("manifest.json")).unwrap();
    let archive_db_before = std::fs::read(archive.join("database.sqlite")).unwrap();

    let restored_parent = Home::new();
    let restored_home = Home(restored_parent.0.join("restored-v67"));
    dim_app_server::storage::restore_store(archive.clone(), restored_home.0.clone()).unwrap();
    assert_eq!(
        std::fs::read(archive.join("manifest.json")).unwrap(),
        archive_manifest_before
    );
    assert_eq!(
        std::fs::read(archive.join("database.sqlite")).unwrap(),
        archive_db_before
    );

    let restored = Store::mount(&restored_home, true).await;
    let upgraded_marker: i64 = Connection::open(restored_home.database())
        .unwrap()
        .query_row("SELECT version FROM agent_store_format", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(upgraded_marker, i64::from(STORE_FORMAT));
    let read_file =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*restored.files)
            .read(
                "v67-backup".into(),
                stored.file_id.clone(),
                0,
                CancellationToken::new(),
            )
            .await
            .unwrap();
    assert_eq!(read_file, payload);
    restored.consumer.shutdown().await.unwrap();
    restored.root.shutdown().await.unwrap();
    drop(restored);

    let upgraded_db = SqliteStorage::open(restored_home.database()).unwrap();
    let upgraded_store = SqliteTimelineStore::new(upgraded_db.clone());
    let auto_permission = PermissionChangedData {
        policy: PermissionPolicy {
            preset: PermissionPreset::AutoReview,
            ..Default::default()
        },
    };
    let review_event = ExtensionEvent::new(
        "auto-review",
        "decision",
        serde_json::json!({
            "callId": "c1",
            "toolName": "exec",
            "outcome": "require_user_approval",
            "reason": "unsandboxed execution",
        }),
    )
    .unwrap();
    let batch = vec![
        StoredEvent {
            event: Arc::new(AgentEvent {
                id: "evt-v68-perm".into(),
                sequence: 2,
                create_at: 2000,
                tags: None,
                parent_call_id: None,
                kind: EventKind::PermissionChanged(auto_permission.clone()),
            }),
            batch_end: 3,
            trace: None,
        },
        StoredEvent {
            event: Arc::new(AgentEvent {
                id: "evt-v68-review".into(),
                sequence: 3,
                create_at: 2002,
                tags: None,
                parent_call_id: None,
                kind: EventKind::Extension(review_event.clone()),
            }),
            batch_end: 3,
            trace: None,
        },
    ];
    let (sender, receiver) = tokio::sync::oneshot::channel();
    upgraded_store
        .append(
            key.clone(),
            batch,
            Box::new(move |result| {
                let _ = sender.send(result);
            }),
        )
        .unwrap();
    receiver.await.unwrap().unwrap();
    upgraded_store.close().await.unwrap();
    upgraded_db.close().await.unwrap();

    let reopened_db = SqliteStorage::open(restored_home.database()).unwrap();
    let reopened_store = SqliteTimelineStore::new(reopened_db.clone());
    let rows = store_events(reopened_store.as_ref(), &key, 1..=3)
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].kind, EventKind::InputMessage(legacy_input));
    assert_eq!(rows[1].kind, EventKind::PermissionChanged(auto_permission));
    assert_eq!(rows[2].kind, EventKind::Extension(review_event));
    reopened_store.close().await.unwrap();
    reopened_db.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn materialize_turns_a_historical_image_lost_after_ownership_into_placeholder_text() {
    use dim_agent_types::*;
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("owner").await;
    let stored =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .put(
                "owner".into(),
                "image.png".into(),
                b"stored bytes".to_vec(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
    let source = ImageSource {
        source_type: ImageSourceType::File,
        media_type: "image/png".into(),
        file_id: Some(stored.file_id.clone()),
        data: None,
        url: None,
    };
    let mut request = ModelRequest::new(
        "provider",
        "model",
        vec![
            Message {
                role: Role::User,
                content: MessageContent::Parts(vec![
                    MessagePart::Image {
                        source: source.clone(),
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "tool".into(),
                        content: ToolContent::Blocks(vec![
                            ToolContentBlock::Text {
                                text: "caption".into(),
                            },
                            ToolContentBlock::Image { source },
                        ]),
                        structured_content: None,
                        is_error: None,
                    },
                ]),
                response_output: None,
            },
            Message {
                role: Role::User,
                content: MessageContent::Parts(vec![MessagePart::Text {
                    provider_metadata: None,
                    text: "operator text".into(),
                    start_time: None,
                    end_time: None,
                }]),
                response_output: None,
            },
        ],
    );
    request.metadata = Some(RequestMetadata {
        session_id: Some("owner".into()),
        turn_input: Some(TurnInput::Operator(1)),
        ..Default::default()
    });
    let request = Arc::new(request);
    let _gap = ReadGapGuard::unlink(
        stored.file_id.clone(),
        stored.path.parent().unwrap().to_path_buf(),
    );
    let rendered = dim_agent_capabilities::file_storage::session_files::materialize(
        &request,
        Some(&store.files),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let MessageContent::Parts(parts) = &rendered.messages[0].content else {
        panic!("the historical message keeps parts")
    };
    assert!(
        parts.iter().any(|part| matches!(
            part,
            MessagePart::Text { text, .. }
                if text == "[Image omitted: the stored file is missing.]"
        )),
        "the image lost during the read becomes the placeholder: {parts:?}"
    );
    assert!(
        parts.iter().all(|part| !matches!(
            part,
            MessagePart::Image { source }
                if source.file_id.as_deref() == Some(&stored.file_id)
        )),
        "no lost file reference survives in the request: {parts:?}"
    );
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn materialize_fails_a_current_image_lost_after_ownership_naming_it() {
    use dim_agent_types::*;
    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("owner").await;
    let stored =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*store.files)
            .put(
                "owner".into(),
                "image.png".into(),
                b"stored bytes".to_vec(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
    let mut request = ModelRequest::new(
        "provider",
        "model",
        vec![Message {
            role: Role::User,
            content: MessageContent::Parts(vec![MessagePart::Image {
                source: ImageSource {
                    source_type: ImageSourceType::File,
                    media_type: "image/png".into(),
                    file_id: Some(stored.file_id.clone()),
                    data: None,
                    url: None,
                },
            }]),
            response_output: None,
        }],
    );
    request.metadata = Some(RequestMetadata {
        session_id: Some("owner".into()),
        turn_input: Some(TurnInput::Operator(0)),
        ..Default::default()
    });
    let request = Arc::new(request);
    let _gap = ReadGapGuard::unlink(
        stored.file_id.clone(),
        stored.path.parent().unwrap().to_path_buf(),
    );
    let failure = dim_agent_capabilities::file_storage::session_files::materialize(
        &request,
        Some(&store.files),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(
        failure.to_string().contains(&stored.file_id),
        "the current-image failure names the attachment: {failure}"
    );
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn restore_upgrades_v70_backup_and_refuses_future_format_archive() {
    use dim_app_server::storage::{STORE_FORMAT, SqliteStorage, backup_store, restore_store};
    use sha2::{Digest, Sha256};

    let home = Home::new();
    let store = Store::mount(&home, true).await;
    store.session("v70-session").await;
    store.consumer.shutdown().await.unwrap();
    store.root.shutdown().await.unwrap();
    drop(store);

    let archive = home.0.join("v70-archive");
    backup_store(home.database(), archive.clone()).unwrap();
    {
        let db_path = archive.join("database.sqlite");
        let connection = Connection::open(&db_path).unwrap();
        connection
            .execute_batch(
                "DROP TABLE plugin_records; DROP TABLE agent_store_format;
                 CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 70));
                 INSERT INTO agent_store_format VALUES (70);",
            )
            .unwrap();
        drop(connection);
        let bytes = std::fs::read(&db_path).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let manifest_path = archive.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["store_format"] = serde_json::json!(70);
        manifest["database"]["bytes"] = serde_json::json!(bytes.len() as u64);
        manifest["database"]["sha256"] = serde_json::json!(sha);
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }

    let manifest_before = std::fs::read(archive.join("manifest.json")).unwrap();
    let db_before = std::fs::read(archive.join("database.sqlite")).unwrap();
    let restored_parent = Home::new();
    let restored_home = Home(restored_parent.0.join("restored-v70"));
    restore_store(archive.clone(), restored_home.0.clone()).unwrap();
    assert_eq!(
        std::fs::read(archive.join("manifest.json")).unwrap(),
        manifest_before
    );
    assert_eq!(
        std::fs::read(archive.join("database.sqlite")).unwrap(),
        db_before
    );

    let upgraded = SqliteStorage::open(restored_home.database()).unwrap();
    let marker: u32 = Connection::open(restored_home.database())
        .unwrap()
        .query_row("SELECT version FROM agent_store_format", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        marker >= 71,
        "the v70 backup upgrade must write at least v71: {marker}"
    );
    assert_eq!(marker, STORE_FORMAT);
    upgraded.close().await.unwrap();

    let future = STORE_FORMAT + 1;
    let future_archive = home.0.join("future-archive");
    backup_store(home.database(), future_archive.clone()).unwrap();
    {
        let db_path = future_archive.join("database.sqlite");
        let connection = Connection::open(&db_path).unwrap();
        connection
            .execute_batch(&format!(
                "DROP TABLE agent_store_format;
                 CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {future}));
                 INSERT INTO agent_store_format VALUES ({future});"
            ))
            .unwrap();
        drop(connection);
        let bytes = std::fs::read(&db_path).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let manifest_path = future_archive.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["store_format"] = serde_json::json!(future);
        manifest["database"]["bytes"] = serde_json::json!(bytes.len() as u64);
        manifest["database"]["sha256"] = serde_json::json!(sha);
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }
    let future_home = Home(restored_parent.0.join("restored-future"));
    assert!(restore_store(future_archive, future_home.0.clone()).is_err());
}
