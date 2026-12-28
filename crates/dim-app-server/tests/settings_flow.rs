use dim_agent_capabilities::{
    file_storage::FileStoragePlugin, host::cancelled_on, methods::RpcError,
};
use dim_agent_runtime::Names;
use dim_agent_runtime::wait_active;
use dim_app_server::{
    methods::settings::SettingsMethodsPlugin,
    methods::{ManagementMethods, ManagementMethodsPlugin},
    settings::{
        AuthorizeProject, Change, ProjectAuthorized, ReadSettings, ReadUser, ReplaceUser, Result,
        Settings, SettingsChanged, SettingsError, SettingsFaceError, SettingsPlugin, SettingsScope,
        SettingsSnapshot, SourceDeclaration, project_authorizations, register_declared_checked,
        settings_changes,
    },
    storage::SqliteStoragePlugin,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberView, Key, TypeKey};
use rutis_loader::resolve::Build;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{fs, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

fn settings_part(home_root: usize, project_roots: Vec<usize>) -> SettingsPlugin {
    let catalog = dim_app_server::catalog();
    let build = Build::default();
    SettingsPlugin::new(&Names::copy(&catalog, &build), home_root, project_roots).unwrap()
}

fn mcp_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: "mcp".into(),
        user_file: "mcp.json".into(),
        project_file: Some(".mcp.json".into()),
        schema: json!({
            "type": "object",
            "required": ["mcpServers"],
            "properties": { "mcpServers": { "type": "object", "default": {} } }
        }),
        user_only: Vec::new(),
    }
}
fn check_mcp(value: &Json) -> std::result::Result<(), &'static str> {
    let document = dim_app_server::mcp::config::McpSettings::from_value(value.clone())
        .map_err(|error| error.reason().unwrap_or("invalid MCP document"))?;
    document
        .validate()
        .map_err(|error| error.reason().unwrap_or("invalid MCP document"))
}
fn to_settings_error(error: SettingsFaceError) -> SettingsError {
    match error {
        SettingsFaceError::UnknownSource => SettingsError::UnknownSource,
        SettingsFaceError::Invalid => SettingsError::InvalidSource,
        SettingsFaceError::InvalidScope { .. } => SettingsError::InvalidScope("invalid scope"),
        SettingsFaceError::InvalidDocument { message } => SettingsError::Document(message),
        SettingsFaceError::UserOnly { pointer } => SettingsError::UserOnlyField(pointer),
        SettingsFaceError::Conflict => SettingsError::Conflict,
        SettingsFaceError::Closed => SettingsError::Closed,
        SettingsFaceError::Cancelled => SettingsError::Cancelled,
        SettingsFaceError::Unsynced { message } => {
            SettingsError::Storage(dim_agent_capabilities::file_storage::FileError::Unsynced {
                message,
            })
        }
        SettingsFaceError::Storage { message } | SettingsFaceError::Rejected { message, .. } => {
            SettingsError::Storage(dim_agent_capabilities::file_storage::FileError::rejected(
                "settings", message,
            ))
        }
    }
}
async fn read_doc<D: serde::de::DeserializeOwned>(
    settings: &Settings,
    source: &str,
    scope: SettingsScope,
    cancel: &CancellationToken,
) -> Result<SettingsSnapshot<D>> {
    let snapshot = settings
        .read_user(
            ReadUser {
                source: source.into(),
                scope,
            },
            cancelled_on(cancel),
        )
        .await
        .map_err(to_settings_error)?;
    let document = serde_json::from_value(snapshot.document)
        .map_err(|e| SettingsError::Document(e.to_string()))?;
    Ok(SettingsSnapshot {
        revision: snapshot.revision,
        document,
    })
}
async fn replace_doc<D: Serialize + serde::de::DeserializeOwned>(
    settings: &Settings,
    source: &str,
    scope: SettingsScope,
    expected_revision: &str,
    document: D,
    cancel: &CancellationToken,
) -> Result<SettingsSnapshot<D>> {
    let value =
        serde_json::to_value(document).map_err(|e| SettingsError::Document(e.to_string()))?;
    let snapshot = settings
        .replace_user(
            ReplaceUser {
                source: source.into(),
                scope,
                expected_revision: expected_revision.to_owned(),
                document: value,
            },
            cancelled_on(cancel),
        )
        .await
        .map_err(to_settings_error)?;
    let document = serde_json::from_value(snapshot.document)
        .map_err(|e| SettingsError::Document(e.to_string()))?;
    Ok(SettingsSnapshot {
        revision: snapshot.revision,
        document,
    })
}

fn project_root_of(settings: &Settings, cwd: &std::path::Path) -> Option<usize> {
    settings
        .authorized_projects()
        .into_iter()
        .find(|authorized| std::path::Path::new(&authorized.cwd) == cwd)
        .map(|authorized| authorized.root)
}
fn project_path_of(settings: &Settings, root: usize) -> Option<std::path::PathBuf> {
    settings
        .authorized_projects()
        .into_iter()
        .find(|authorized| authorized.root == root)
        .map(|authorized| std::path::PathBuf::from(authorized.cwd))
}
fn hold_file(
    files: &Arc<dim_agent_capabilities::file_storage::FileStorage>,
    path: String,
) -> (
    tokio::task::JoinHandle<()>,
    tokio::sync::oneshot::Receiver<()>,
) {
    let files = files.clone();
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let entered = Arc::new(std::sync::Mutex::new(Some(entered)));
    let task = tokio::spawn(async move {
        let _ = files
            .write(
                &Ctx::root().unwrap(),
                dim_agent_capabilities::file_storage::WriteRequest {
                    path,
                    permissions: dim_agent_capabilities::file_storage::Permissions::Preserve,
                },
                move || {
                    let entered = entered.clone();
                    Box::pin(async move {
                        if let Some(entered) = entered.lock().unwrap().take() {
                            let _ = entered.send(());
                        }
                        std::future::pending::<()>().await;
                        Ok(None)
                    })
                },
            )
            .await;
    });
    (task, entered_rx)
}

fn native_settings_part(home_root: usize, project_roots: Vec<usize>) -> SettingsPlugin {
    let catalog = dim_app_server::catalog();
    let build = Build::default();
    SettingsPlugin::native(&Names::copy(&catalog, &build), home_root, project_roots).unwrap()
}

type Register = Arc<dyn Fn(&Settings, &Ctx) -> rutis::Result<()> + Send + Sync>;
struct Owner {
    name: &'static str,
    settings: Key<Settings>,
    register: Register,
}
fn owner(
    name: &'static str,
    register: impl Fn(&Settings, &Ctx) -> rutis::Result<()> + Send + Sync + 'static,
) -> Owner {
    let catalog = dim_app_server::catalog();
    let build = Build::default();
    Owner {
        name,
        settings: Names::copy(&catalog, &build).key().unwrap(),
        register: Arc::new(register),
    }
}
impl DynPlugin for Owner {
    fn name(&self) -> &str {
        self.name
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            (self.register)(&settings, ctx)?;
            Ok(Effect::Done)
        })
    }
}

type Captured = tokio::sync::watch::Sender<
    Option<(
        std::sync::Arc<Settings>,
        std::sync::Arc<rutis_loader::Loader>,
    )>,
>;
struct ProcessSettings {
    capture: Captured,
    settings: Key<Settings>,
}
impl ProcessSettings {
    fn new(names: &Names<'_>, capture: Captured) -> rutis::Result<Self> {
        Ok(Self {
            capture,
            settings: names.key()?,
        })
    }
}
impl DynPlugin for ProcessSettings {
    fn name(&self) -> &str {
        "test.process-settings"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), TypeKey::of::<rutis_loader::Loader>()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let loader = ctx.require::<rutis_loader::Loader>()?;
            self.capture.send_replace(Some((settings, loader)));
            Ok(Effect::Done)
        })
    }
}

fn listen<E: rutis::Event<Value = ()> + Clone>(
    root: &Ctx,
    name: &str,
) -> tokio::sync::watch::Receiver<Vec<E>> {
    let log = std::sync::Arc::new(tokio::sync::watch::Sender::new(Vec::new()));
    let sender = log.clone();
    root.listen::<E>()
        .name(name)
        .on(move |event, _| {
            sender.send_modify(|log| log.push((*event).clone()));
            async { Ok(None) }
        })
        .unwrap();
    log.subscribe()
}
async fn saw<E: Clone>(
    changes: &mut tokio::sync::watch::Receiver<Vec<E>>,
    seen: impl Fn(&E) -> bool,
) {
    tokio::time::timeout(
        Duration::from_secs(5),
        changes.wait_for(|log| log.iter().any(&seen)),
    )
    .await
    .unwrap()
    .unwrap();
}

fn change(scope: SettingsScope, revision: &str) -> impl Fn(&SettingsChanged) -> bool + '_ {
    move |c| c.source == "example" && c.scope == scope && c.revision == revision
}

#[tokio::test]
async fn server_reload_preserves_project_root_identity_and_settings() {
    use dim_agent_capabilities::defaults;
    use dim_agent_runtime::{AgentBuilder, AgentConfig, Feature, SessionConfig};
    use dim_app_server::{ServerConfig, mcp::config::McpSettings, serve};

    tokio::time::timeout(Duration::from_secs(10), async {
        let home = home();
        let project_a = home.join("project-a");
        let project_b = home.join("project-b");
        for (project, marker) in [(&project_a, "a"), (&project_b, "b")] {
            fs::create_dir(project).unwrap();
            fs::write(
                project.join(".mcp.json"),
                serde_json::json!({"mcpServers":{},"project":marker}).to_string(),
            )
            .unwrap();
        }
        let (capture, mut services) = tokio::sync::watch::channel(None);
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_hosts(&mut builder);
        defaults::install(&mut builder);
        builder.require_feature(
            Feature::new("test.process-settings").session("test.process-settings", move |names| {
                Ok(Box::new(ProcessSettings::new(names, capture.clone())?))
            }),
        );
        let server = serve(
            builder,
            ServerConfig {
                product_home: Some(home.clone()),
                target_home: Some(home.join("runtime")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let _session = server
            .agent()
            .unwrap()
            .create_session(SessionConfig::default(), Default::default())
            .await
            .unwrap();
        let (settings, loader) = services.borrow().clone().unwrap();
        let cancel = CancellationToken::new();
        let root_a = settings
            .authorize_project(
                AuthorizeProject {
                    cwd: project_a.to_string_lossy().into_owned(),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        async fn read_mcp(
            settings: &Settings,
            scope: SettingsScope,
            cancel: &CancellationToken,
        ) -> Result<SettingsSnapshot<McpSettings>> {
            let snapshot =
                dim_app_server::settings::read_private(settings, "mcp", scope, cancel).await?;
            let document = serde_json::from_value(snapshot.document)
                .map_err(|e| SettingsError::Document(e.to_string()))?;
            Ok(SettingsSnapshot {
                revision: snapshot.revision,
                document,
            })
        }
        let expected = read_mcp(&settings, SettingsScope::Project(root_a), &cancel)
            .await
            .unwrap();
        loader.restart("FileStorage").await.unwrap();
        let current = services
            .wait_for(|value| {
                value
                    .as_ref()
                    .is_some_and(|(current, _)| !std::sync::Arc::ptr_eq(current, &settings))
            })
            .await
            .unwrap()
            .as_ref()
            .unwrap()
            .0
            .clone();
        assert!(matches!(
            read_mcp(&settings, SettingsScope::Project(root_a), &cancel).await,
            Err(SettingsError::Closed)
        ));
        assert_eq!(project_root_of(&current, &project_a), Some(root_a));
        let root_b = current
            .authorize_project(
                AuthorizeProject {
                    cwd: project_b.to_string_lossy().into_owned(),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        assert_ne!(root_a, root_b);
        assert_eq!(
            current
                .authorize_project(
                    AuthorizeProject {
                        cwd: project_a.to_string_lossy().into_owned(),
                    },
                    cancelled_on(&cancel),
                )
                .await
                .unwrap(),
            root_a
        );
        assert!(
            read_mcp(&current, SettingsScope::Project(root_a), &cancel)
                .await
                .unwrap()
                == expected
        );
        assert!(
            read_mcp(&current, SettingsScope::Project(root_b), &cancel)
                .await
                .unwrap()
                .document
                != expected.document
        );
        server.shutdown();
        server.join().await.unwrap();
        fs::remove_dir_all(home).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn late_workspace_authorization_and_settings_survive_dependency_reload() {
    use dim_app_server::mcp::config::McpSettings;
    let home = home();
    let root = Ctx::root().unwrap();
    let views = vec![
        root.plugin(FileStoragePlugin::new(vec![home.clone()])),
        root.plugin(settings_part(0, vec![])),
        root.plugin(owner("test.mcp", |settings, ctx| {
            register_declared_checked(settings, ctx, mcp_declaration(), check_mcp).map(|_| ())
        })),
    ];
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let settings = root.get::<Settings>().unwrap();
    let project = home.join("later");
    fs::create_dir(&project).unwrap();
    assert_eq!(project_root_of(&settings, &project), None);
    let mut authorized = listen::<ProjectAuthorized>(&root, &project_authorizations());
    let (first, same) = tokio::join!(
        settings.authorize_project(
            AuthorizeProject {
                cwd: project.to_string_lossy().into_owned(),
            },
            cancelled_on(&cancel),
        ),
        settings.authorize_project(
            AuthorizeProject {
                cwd: project.to_string_lossy().into_owned(),
            },
            cancelled_on(&cancel),
        )
    );
    let project_root = first.unwrap();
    assert_eq!(project_root, same.unwrap());
    let barrier = home.join("barrier");
    fs::create_dir(&barrier).unwrap();
    let barrier_str = barrier.to_string_lossy().into_owned();
    let project_str = project.to_string_lossy().into_owned();
    settings
        .authorize_project(
            AuthorizeProject {
                cwd: barrier_str.clone(),
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    saw(&mut authorized, |a: &ProjectAuthorized| {
        a.cwd == barrier_str
    })
    .await;
    let announced: Vec<_> = authorized
        .borrow()
        .iter()
        .filter(|a| a.cwd == project_str)
        .map(|a| a.root)
        .collect();
    assert_eq!(announced, [project_root]);
    let scope = SettingsScope::Project(project_root);
    let snapshot = read_doc::<McpSettings>(&settings, "mcp", scope, &cancel)
        .await
        .unwrap();
    let document = serde_json::from_value::<McpSettings>(serde_json::json!({"mcpServers":{"late":{"command":"node","enabled":false}},"future":{"keep":7}})).unwrap();
    let saved = replace_doc(
        &settings,
        "mcp",
        scope,
        &snapshot.revision,
        document,
        &cancel,
    )
    .await
    .unwrap();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        settings
            .authorize_project(
                AuthorizeProject {
                    cwd: home.to_string_lossy().into_owned(),
                },
                cancelled_on(&cancelled),
            )
            .await,
        Err(SettingsFaceError::Cancelled)
    ));
    assert_eq!(project_root_of(&settings, &home), None);
    for plugin in [&views[1], &views[0]] {
        let old = root.get::<Settings>().unwrap();
        plugin.restart().await.unwrap();
        wait_active(&root, &views, Duration::from_secs(5), &cancel)
            .await
            .unwrap();
        let current = root.get::<Settings>().unwrap();
        assert!(matches!(
            old.authorize_project(
                AuthorizeProject {
                    cwd: project.to_string_lossy().into_owned(),
                },
                cancelled_on(&cancel),
            )
            .await,
            Err(SettingsFaceError::Closed)
        ));
        assert_eq!(project_root_of(&current, &project), Some(project_root));
        assert_eq!(
            current
                .authorize_project(
                    AuthorizeProject {
                        cwd: project.to_string_lossy().into_owned(),
                    },
                    cancelled_on(&cancel),
                )
                .await
                .unwrap(),
            project_root
        );
        assert!(
            read_doc::<McpSettings>(&current, "mcp", scope, &cancel)
                .await
                .unwrap()
                == saved
        );
    }
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Document {
    value: String,
}
impl Document {
    fn declaration() -> SourceDeclaration {
        SourceDeclaration {
            source: "example".into(),
            user_file: "example.json".into(),
            project_file: Some(".example.json".into()),
            schema: json!({
                "type": "object",
                "properties": { "value": { "type": "string", "default": "" } }
            }),
            user_only: Vec::new(),
        }
    }
    fn check(value: &Json) -> std::result::Result<(), &'static str> {
        let doc: Document = serde_json::from_value(value.clone()).map_err(|_| "invalid example")?;
        if doc.value == "invalid" {
            Err("invalid example")
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Other {
    value: String,
}
impl Other {
    fn declaration() -> SourceDeclaration {
        SourceDeclaration {
            source: "other".into(),
            user_file: "other.json".into(),
            project_file: None,
            schema: json!({
                "type": "object",
                "properties": { "value": { "type": "string", "default": "" } }
            }),
            user_only: Vec::new(),
        }
    }
}
fn home() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("dim-settings-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&path).unwrap();
    path.canonicalize().unwrap()
}

#[tokio::test]
async fn native_import_plain_v13_cas_failure_and_restart() {
    let home = home();
    let database = home.join("settings.sqlite");
    let original = br#"{"value":"original"}"#;
    fs::write(home.join("example.json"), original).unwrap();
    fs::write(home.join("other.json"), b"broken").unwrap();
    let cancel = CancellationToken::new();
    let mut saved = None;
    for restarted in [false, true] {
        let root = Ctx::root().unwrap();
        let views = vec![
            root.plugin(FileStoragePlugin::new(vec![home.clone()])),
            root.plugin(SqliteStoragePlugin::new(database.clone())),
            root.plugin(native_settings_part(0, vec![])),
            root.plugin(owner("test.documents", |settings, ctx| {
                register_declared_checked(settings, ctx, Document::declaration(), Document::check)?;
                settings.register(ctx, Other::declaration())?;
                register_declared_checked(settings, ctx, mcp_declaration(), check_mcp).map(|_| ())
            })),
        ];
        wait_active(&root, &views, Duration::from_secs(5), &cancel)
            .await
            .unwrap();
        let settings = root.get::<Settings>().unwrap();
        let mut changes = listen::<SettingsChanged>(&root, &settings_changes("example"));
        assert!(changes.borrow_and_update().is_empty());
        let current = read_doc::<Document>(&settings, "example", SettingsScope::User, &cancel)
            .await
            .unwrap();
        assert!(!changes.has_changed().unwrap());
        let db = rusqlite::Connection::open(&database).unwrap();
        if restarted {
            assert_eq!(Some(current), saved);
        } else {
            assert_eq!(current.revision, "native:user/example:1");
            assert_eq!(current.document.value, "original");
            let (body, imported): (String, String) = db.query_row("SELECT document, imported_revision FROM settings_documents WHERE source='user/example'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            assert_eq!(
                serde_json::from_str::<Document>(&body).unwrap(),
                current.document
            );
            assert_eq!(imported.len(), 64);
            assert_eq!(fs::read(home.join("example.json")).unwrap(), original);
            assert!(matches!(
                read_doc::<Other>(&settings, "other", SettingsScope::User, &cancel).await,
                Err(SettingsError::Document(_))
            ));
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM settings_documents WHERE source='user/other'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            fs::write(home.join("other.json"), br#"{"value":"repaired"}"#).unwrap();
            let other = read_doc::<Other>(&settings, "other", SettingsScope::User, &cancel)
                .await
                .unwrap();
            replace_doc(
                &settings,
                "other",
                SettingsScope::User,
                &other.revision,
                Other::default(),
                &cancel,
            )
            .await
            .unwrap();
            assert!(!changes.has_changed().unwrap());
            db.execute_batch("CREATE TRIGGER fail_save BEFORE UPDATE ON settings_documents BEGIN SELECT RAISE(ABORT, 'save failed'); END").unwrap();
            let next = Document {
                value: "saved".into(),
            };
            assert!(matches!(
                replace_doc(
                    &settings,
                    "example",
                    SettingsScope::User,
                    &current.revision,
                    next.clone(),
                    &cancel
                )
                .await,
                Err(SettingsError::Storage(_))
            ));
            assert_eq!(
                read_doc::<Document>(&settings, "example", SettingsScope::User, &cancel)
                    .await
                    .unwrap(),
                current
            );
            assert!(!changes.has_changed().unwrap());
            db.execute_batch("DROP TRIGGER fail_save").unwrap();
            let (a, b) = tokio::join!(
                replace_doc(
                    &settings,
                    "example",
                    SettingsScope::User,
                    &current.revision,
                    next.clone(),
                    &cancel
                ),
                replace_doc(
                    &settings,
                    "example",
                    SettingsScope::User,
                    &current.revision,
                    next,
                    &cancel
                )
            );
            let winner = match (a, b) {
                (Ok(value), Err(SettingsError::Conflict))
                | (Err(SettingsError::Conflict), Ok(value)) => value,
                result => panic!("unexpected CAS: {result:?}"),
            };
            saw(&mut changes, change(SettingsScope::User, &winner.revision)).await;
            assert_eq!(winner.revision, "native:user/example:2");
            saved = Some(winner);
            fs::write(home.join("example.json"), b"ignored malformed legacy data").unwrap();
            db.execute("INSERT INTO settings_documents(source,version,document,imported_revision) VALUES ('user/mcp',7,'{\"mcpServers\":{},\"extension\":\"v13\"}','missing')", []).unwrap();
            let compat = read_doc::<dim_app_server::mcp::config::McpSettings>(
                &settings,
                "mcp",
                SettingsScope::User,
                &cancel,
            )
            .await
            .unwrap();
            assert_eq!(compat.revision, "native:user/mcp:7");
            assert!(compat.document.entries().is_empty());
            assert_eq!(compat.document.extra["extension"], "v13");
            assert_eq!(
                db.query_row(
                    "SELECT imported_revision FROM settings_documents WHERE source='user/example'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
                imported
            );
        }
        root.shutdown().await.unwrap();
        assert!(matches!(
            read_doc::<Document>(&settings, "example", SettingsScope::User, &cancel).await,
            Err(SettingsError::Closed)
        ));
    }
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn file_cas_project_isolation_notifications_and_accepted_work_ownership() {
    let home = home();
    let project = home.join("project");
    let second = home.join("second");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&second).unwrap();
    let root = Ctx::root().unwrap();
    let views = vec![
        root.plugin(FileStoragePlugin::new(vec![
            home.clone(),
            project.clone(),
            second.clone(),
        ])),
        root.plugin(settings_part(0, vec![1, 2])),
        root.plugin(owner("test.document", |settings, ctx| {
            register_declared_checked(settings, ctx, Document::declaration(), Document::check)
                .map(|_| ())
        })),
    ];
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let settings = root.get::<Settings>().unwrap();
    let files = root
        .get::<dim_agent_capabilities::file_storage::FileStorage>()
        .unwrap();
    let mut changes = listen::<SettingsChanged>(&root, &settings_changes("example"));
    let empty = read_doc::<Document>(&settings, "example", SettingsScope::User, &cancel)
        .await
        .unwrap();
    assert_eq!(empty.revision, "missing");
    let document = Document {
        value: "saved".into(),
    };
    let (a, b) = tokio::join!(
        replace_doc(
            &settings,
            "example",
            SettingsScope::User,
            &empty.revision,
            document.clone(),
            &cancel
        ),
        replace_doc(
            &settings,
            "example",
            SettingsScope::User,
            &empty.revision,
            document.clone(),
            &cancel
        )
    );
    let saved = match (a, b) {
        (Ok(value), Err(SettingsError::Conflict)) | (Err(SettingsError::Conflict), Ok(value)) => {
            value
        }
        result => panic!("unexpected file CAS: {result:?}"),
    };
    saw(&mut changes, change(SettingsScope::User, &saved.revision)).await;
    assert_eq!(project_path_of(&settings, 1).unwrap(), project);
    assert_eq!(settings.authorized_projects().len(), 2);
    assert!(matches!(
        read_doc::<Document>(&settings, "example", SettingsScope::Project(0), &cancel).await,
        Err(SettingsError::InvalidScope(_))
    ));
    let a = read_doc::<Document>(&settings, "example", SettingsScope::Project(1), &cancel)
        .await
        .unwrap();
    let b = read_doc::<Document>(&settings, "example", SettingsScope::Project(2), &cancel)
        .await
        .unwrap();
    let before = 1;
    let project_saved = replace_doc(
        &settings,
        "example",
        SettingsScope::Project(1),
        &a.revision,
        document.clone(),
        &cancel,
    )
    .await
    .unwrap();
    saw(
        &mut changes,
        change(SettingsScope::Project(1), &project_saved.revision),
    )
    .await;
    assert_eq!(
        read_doc::<Document>(&settings, "example", SettingsScope::Project(2), &cancel)
            .await
            .unwrap(),
        b
    );
    let other_saved = replace_doc(
        &settings,
        "example",
        SettingsScope::Project(2),
        &b.revision,
        Document {
            value: "other project".into(),
        },
        &cancel,
    )
    .await
    .unwrap();
    saw(
        &mut changes,
        change(SettingsScope::Project(2), &other_saved.revision),
    )
    .await;
    assert_eq!(changes.borrow().len(), before + 2);
    assert_eq!(
        read_doc::<Document>(&settings, "example", SettingsScope::Project(1), &cancel)
            .await
            .unwrap()
            .revision,
        project_saved.revision
    );
    assert!(!changes.has_changed().unwrap());
    fs::write(project.join(".example.json"), b"corrupt").unwrap();
    assert!(matches!(
        read_doc::<Document>(&settings, "example", SettingsScope::Project(1), &cancel).await,
        Err(SettingsError::Document(_))
    ));
    fs::write(project.join(".example.json"), br#"{"value":"repaired"}"#).unwrap();
    assert_eq!(
        read_doc::<Document>(&settings, "example", SettingsScope::Project(1), &cancel)
            .await
            .unwrap()
            .document
            .value,
        "repaired"
    );
    fs::write(home.join("example.json"), br#"{"value":"external"}"#).unwrap();
    assert!(matches!(
        replace_doc(
            &settings,
            "example",
            SettingsScope::User,
            &saved.revision,
            document.clone(),
            &cancel
        )
        .await,
        Err(SettingsError::Conflict)
    ));
    let current = read_doc::<Document>(&settings, "example", SettingsScope::User, &cancel)
        .await
        .unwrap();
    let path = home.join("example.json").to_string_lossy().into_owned();
    let (lock, entered) = hold_file(&files, path.clone());
    entered.await.unwrap();
    let stopped = CancellationToken::new();
    let pending = replace_doc(
        &settings,
        "example",
        SettingsScope::User,
        &current.revision,
        document.clone(),
        &stopped,
    );
    tokio::pin!(pending);
    tokio::select! {
        result = &mut pending => panic!("the update did not wait: {result:?}"),
        _ = tokio::time::sleep(Duration::from_millis(50)) => {}
    }
    stopped.cancel();
    assert!(matches!(pending.await, Err(SettingsError::Cancelled)));
    assert!(!changes.has_changed().unwrap());
    lock.abort();
    let saved = replace_doc(
        &settings,
        "example",
        SettingsScope::User,
        &current.revision,
        document.clone(),
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(saved.document, document);
    saw(&mut changes, change(SettingsScope::User, &saved.revision)).await;
    assert!(matches!(
        replace_doc(
            &settings,
            "example",
            SettingsScope::User,
            &current.revision,
            document.clone(),
            &cancel
        )
        .await,
        Err(SettingsError::Conflict)
    ));
    assert!(matches!(
        replace_doc(
            &settings,
            "example",
            SettingsScope::User,
            &current.revision,
            document.clone(),
            &cancel
        )
        .await,
        Err(SettingsError::Conflict)
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(home.join("example.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let (lock, entered) = hold_file(&files, path.clone());
    entered.await.unwrap();
    {
        let update = replace_doc(
            &settings,
            "example",
            SettingsScope::User,
            &saved.revision,
            Document::default(),
            &cancel,
        );
        tokio::pin!(update);
        tokio::select! { result = &mut update => panic!("unexpected {result:?}"), _ = tokio::time::sleep(Duration::from_millis(50)) => {} }
    }
    views[1].dispose().await.unwrap();
    lock.abort();
    assert!(matches!(
        replace_doc(
            &settings,
            "example",
            SettingsScope::User,
            &saved.revision,
            Document::default(),
            &cancel
        )
        .await,
        Err(SettingsError::Closed)
    ));
    let view = root.plugin(settings_part(0, vec![1, 2]));
    wait_active(
        &root,
        &[view, views[2].clone()],
        Duration::from_secs(5),
        &cancel,
    )
    .await
    .unwrap();
    let fresh = root.get::<Settings>().unwrap();
    assert_eq!(
        read_doc::<Document>(&fresh, "example", SettingsScope::User, &cancel)
            .await
            .unwrap(),
        saved
    );
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn sources_appear_while_registered_and_names_are_exclusive() {
    let home = home();
    let root = Ctx::root().unwrap();
    let views = vec![
        root.plugin(FileStoragePlugin::new(vec![home.clone()])),
        root.plugin(settings_part(0, vec![])),
    ];
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let settings = root.get::<Settings>().unwrap();
    assert!(matches!(
        read_doc::<Document>(&settings, "example", SettingsScope::User, &cancel).await,
        Err(SettingsError::UnknownSource)
    ));
    assert!(matches!(
        settings
            .read_user(
                ReadUser {
                    source: "declared".into(),
                    scope: SettingsScope::User,
                },
                cancelled_on(&cancel),
            )
            .await,
        Err(SettingsFaceError::UnknownSource)
    ));
    let source = root.plugin(owner("test.owner", |settings, ctx| {
        register_declared_checked(settings, ctx, Document::declaration(), Document::check)?;
        settings.register(ctx, declaration("declared"))?;
        Ok(())
    }));
    wait_active(
        &root,
        std::slice::from_ref(&source),
        Duration::from_secs(5),
        &cancel,
    )
    .await
    .unwrap();
    let empty = read_doc::<Document>(&settings, "example", SettingsScope::User, &cancel)
        .await
        .unwrap();
    let saved = replace_doc(
        &settings,
        "example",
        SettingsScope::User,
        &empty.revision,
        Document {
            value: "kept".into(),
        },
        &cancel,
    )
    .await
    .unwrap();
    assert!(
        settings
            .read_user(
                ReadUser {
                    source: "declared".into(),
                    scope: SettingsScope::User,
                },
                cancelled_on(&cancel),
            )
            .await
            .is_ok()
    );
    let mut bad_path = declaration("bad");
    bad_path.user_file = "../escape.json".into();
    let mut same_namespace = declaration("example");
    same_namespace.user_file = "same-namespace.json".into();
    let mut same_file = declaration("same-file");
    same_file.user_file = "example.json".into();
    assert!(settings.register(&root, bad_path).is_err());
    assert!(settings.register(&root, same_namespace).is_err());
    assert!(settings.register(&root, same_file).is_err());
    assert!(
        register_declared_checked(&settings, &root, Document::declaration(), Document::check)
            .is_err()
    );
    assert!(settings.register(&root, declaration("example")).is_err());
    assert!(
        read_doc::<Document>(&settings, "missing-source", SettingsScope::User, &cancel)
            .await
            .is_err()
    );
    source.dispose().await.unwrap();
    assert!(matches!(
        read_doc::<Document>(&settings, "example", SettingsScope::User, &cancel).await,
        Err(SettingsError::UnknownSource)
    ));
    assert!(matches!(
        settings
            .read_user(
                ReadUser {
                    source: "declared".into(),
                    scope: SettingsScope::User,
                },
                cancelled_on(&cancel),
            )
            .await,
        Err(SettingsFaceError::UnknownSource)
    ));
    assert!(home.join("example.json").exists());
    register_declared_checked(&settings, &root, Document::declaration(), Document::check).unwrap();
    assert_eq!(
        read_doc::<Document>(&settings, "example", SettingsScope::User, &cancel)
            .await
            .unwrap(),
        saved
    );
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

fn declaration(source: &str) -> SourceDeclaration {
    SourceDeclaration {
        source: source.into(),
        user_file: format!("{source}.json"),
        project_file: Some(format!(".{source}.json")),
        schema: json!({
            "type": "object",
            "properties": {
                "searchService": {
                    "type": "object",
                    "properties": {
                        "kind": {"type": "string"},
                        "apiKey": {"type": "string"}
                    },
                    "required": ["kind"]
                },
                "maxResults": {"type": "integer", "minimum": 1, "default": 5}
            },
            "additionalProperties": false
        }),
        user_only: vec!["/searchService".into()],
    }
}

fn client_sources(home: &std::path::Path, root: &Ctx) -> Vec<FiberView> {
    let catalog = dim_app_server::catalog();
    let build = Build::default();
    vec![
        root.plugin(FileStoragePlugin::new(vec![home.to_owned()])),
        root.plugin(settings_part(0, vec![])),
        root.plugin(ManagementMethodsPlugin::typed(&catalog).unwrap()),
        root.plugin(SettingsMethodsPlugin::new(&Names::copy(&catalog, &build)).unwrap()),
    ]
}

async fn client_call(
    root: &Ctx,
    method: &str,
    params: Json,
) -> std::result::Result<Json, RpcError> {
    let table = root.get::<ManagementMethods>().unwrap();
    ManagementMethods::call(
        &table,
        method.to_owned(),
        params,
        None,
        CancellationToken::new(),
        |_| {},
    )
    .unwrap()
    .reply
    .await
    .unwrap()
}

#[tokio::test]
async fn declared_source_owner_and_client_writes_in_both_profiles() {
    for native in [false, true] {
        let home = home();
        let project = home.join("project");
        fs::create_dir(&project).unwrap();
        let root = Ctx::root().unwrap();
        let settings_plugin = if native {
            native_settings_part(0, vec![])
        } else {
            settings_part(0, vec![])
        };
        let mut views = vec![root.plugin(FileStoragePlugin::new(vec![home.clone()]))];
        if native {
            views.push(root.plugin(SqliteStoragePlugin::new(home.join("settings.sqlite"))));
        }
        views.push(root.plugin(settings_plugin));
        let owner_binding = Arc::new(std::sync::Mutex::new(None));
        let capture = owner_binding.clone();
        views.push(root.plugin(owner("test.declared", move |settings, ctx| {
            let source = settings.register(ctx, declaration("example"))?;
            *capture.lock().unwrap() = Some(source);
            Ok(())
        })));
        let cancel = CancellationToken::new();
        wait_active(&root, &views, Duration::from_secs(5), &cancel)
            .await
            .unwrap();
        let owner_source = owner_binding.lock().unwrap().take().unwrap();
        let wrong_source = dim_app_server::settings::SourceId {
            instance: "0".into(),
            source: "example".into(),
        };
        let settings = root.get::<Settings>().unwrap();
        let mut changes = listen::<SettingsChanged>(&root, &settings_changes("example"));

        let first = settings
            .read_user(
                ReadUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        assert_eq!(first.document, json!({"maxResults": 5}));
        assert_eq!(
            settings
                .read(
                    ReadSettings {
                        source: owner_source.clone(),
                        scope: SettingsScope::User,
                    },
                    cancelled_on(&cancel),
                )
                .await
                .unwrap(),
            json!({"maxResults": 5})
        );
        assert!(matches!(
            settings
                .read(
                    ReadSettings {
                        source: wrong_source.clone(),
                        scope: SettingsScope::User,
                    },
                    cancelled_on(&cancel),
                )
                .await,
            Err(SettingsFaceError::Invalid)
        ));
        let initial = if native {
            "native:user/example:1"
        } else {
            "missing"
        };
        assert_eq!(first.revision, initial);

        let saved = settings
            .replace_user(
                ReplaceUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                    expected_revision: first.revision.clone(),
                    document: json!({"maxResults": 7}),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        assert_eq!(saved.document, json!({"maxResults": 7}));
        assert_ne!(saved.revision, first.revision);

        let conflict = settings
            .replace_user(
                ReplaceUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                    expected_revision: first.revision.clone(),
                    document: json!({"maxResults": 8}),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(conflict, SettingsFaceError::Conflict),
            "{conflict}"
        );
        for document in [json!({"maxResults": 0}), json!([])] {
            let error = settings
                .replace_user(
                    ReplaceUser {
                        source: "example".into(),
                        scope: SettingsScope::User,
                        expected_revision: saved.revision.clone(),
                        document,
                    },
                    cancelled_on(&cancel),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(error, SettingsFaceError::InvalidDocument { .. }),
                "{error}"
            );
        }
        let again = settings
            .read_user(
                ReadUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        assert_eq!(again.revision, saved.revision);

        let service = json!({"kind": "web", "apiKey": "web-search"});
        let third = settings
            .replace_user(
                ReplaceUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                    expected_revision: saved.revision.clone(),
                    document: json!({"maxResults": 7, "searchService": service}),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap()
            .revision;
        let refused = settings
            .change(
                Change {
                    source: owner_source.clone(),
                    scope: SettingsScope::User,
                },
                |_| Box::pin(async { Ok(json!({"searchService": {"kind": "other"}})) }),
                cancelled_on(&cancel),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(refused, SettingsFaceError::UserOnly { ref pointer } if pointer == "/searchService"),
            "{refused}"
        );
        let rejected = settings
            .change(
                Change {
                    source: owner_source.clone(),
                    scope: SettingsScope::User,
                },
                |_| {
                    Box::pin(async {
                        Err(SettingsFaceError::Rejected {
                            reason: "owner_rule".into(),
                            message: "refused by owner".into(),
                        })
                    })
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(
                rejected,
                SettingsFaceError::Rejected { ref reason, .. } if reason == "owner_rule"
            ),
            "{rejected}"
        );
        assert!(matches!(
            settings
                .change(
                    Change {
                        source: wrong_source,
                        scope: SettingsScope::User,
                    },
                    |doc| Box::pin(async move { Ok(doc) }),
                    cancelled_on(&cancel),
                )
                .await,
            Err(SettingsFaceError::Invalid)
        ));
        let owner_changed = settings
            .change(
                Change {
                    source: owner_source.clone(),
                    scope: SettingsScope::User,
                },
                |mut doc| {
                    Box::pin(async move {
                        doc["maxResults"] = json!(8);
                        Ok(doc)
                    })
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        assert_eq!(
            owner_changed,
            json!({"maxResults": 8, "searchService": service})
        );
        let after_owner = settings
            .read_user(
                ReadUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap()
            .revision;
        saw(&mut changes, change(SettingsScope::User, &after_owner)).await;
        let kept = settings
            .replace_user(
                ReplaceUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                    expected_revision: after_owner.clone(),
                    document: json!({"searchService": service}),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        let stored = json!({"maxResults": 5, "searchService": service});
        assert_eq!(kept.document, stored);
        saw(&mut changes, change(SettingsScope::User, &kept.revision)).await;

        let fourth = kept.revision;
        let stored = json!({"maxResults": 6, "searchService": service});
        let kept = settings
            .replace_user(
                ReplaceUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                    expected_revision: fourth.clone(),
                    document: stored.clone(),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        assert_eq!(kept.document, stored);
        let fifth = kept.revision.clone();
        assert_ne!(fifth, fourth);
        saw(&mut changes, change(SettingsScope::User, &fifth)).await;
        let announced: Vec<_> = changes
            .borrow()
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
        assert_eq!(
            announced,
            [&saved.revision, &third, &after_owner, &fourth, &fifth].map(
                |revision| json!({"source": "example", "scope": "user", "revision": revision})
            )
        );
        if native {
            let db = rusqlite::Connection::open(home.join("settings.sqlite")).unwrap();
            let body: String = db
                .query_row(
                    "SELECT document FROM settings_documents WHERE source='user/example'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(serde_json::from_str::<Json>(&body).unwrap(), stored);
            assert!(!home.join("example.json").exists());
        } else {
            let file = fs::read(home.join("example.json")).unwrap();
            assert_eq!(serde_json::from_slice::<Json>(&file).unwrap(), stored);
        }

        let unauthorized = settings
            .read_user(
                ReadUser {
                    source: "example".into(),
                    scope: SettingsScope::Project(99),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(unauthorized, SettingsFaceError::InvalidScope { .. }),
            "{unauthorized}"
        );
        let mut authorized = listen::<ProjectAuthorized>(&root, &project_authorizations());
        let project_root = settings
            .authorize_project(
                AuthorizeProject {
                    cwd: project.to_string_lossy().into_owned(),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        saw(&mut authorized, |a: &ProjectAuthorized| {
            a.root == project_root
        })
        .await;
        let listed = json!({"root": project_root, "cwd": project});
        assert_eq!(
            serde_json::to_value(&authorized.borrow()[0]).unwrap(),
            listed
        );
        assert_eq!(
            serde_json::to_value(settings.authorized_projects()).unwrap(),
            json!([listed])
        );
        let in_project = settings
            .read_user(
                ReadUser {
                    source: "example".into(),
                    scope: SettingsScope::Project(project_root),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(in_project).unwrap(),
            json!({"revision": "missing", "document": {"maxResults": 5}})
        );

        let mcp = settings
            .read_user(
                ReadUser {
                    source: "mcp".into(),
                    scope: SettingsScope::User,
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap_err();
        assert!(matches!(mcp, SettingsFaceError::UnknownSource), "{mcp}");
        root.shutdown().await.unwrap();
        let closed = settings
            .read_user(
                ReadUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap_err();
        assert!(matches!(closed, SettingsFaceError::Closed), "{closed}");
        fs::remove_dir_all(home).unwrap();
    }
}

#[tokio::test]
async fn invalid_or_conflicting_registrations_fail_the_owner() {
    let mut unreachable = declaration("example");
    unreachable.user_only = vec!["/searchService/missing".into()];
    let mut invalid_default = declaration("example");
    invalid_default.schema["properties"]["maxResults"]["default"] = json!(0);
    let mut escaping = declaration("example");
    escaping.user_file = "../example.json".into();
    let cases: Vec<(Vec<SourceDeclaration>, &str)> = vec![
        (
            vec![declaration("mcp")],
            "settings source mcp: its name or file is registered already",
        ),
        (
            vec![declaration("example"), declaration("example")],
            "settings source example: its name or file is registered already",
        ),
        (
            vec![unreachable],
            "settings source example: user-only pointer /searchService/missing does not name a declared member",
        ),
        (
            vec![invalid_default],
            "settings source example: default document is invalid",
        ),
        (
            vec![escaping],
            "settings source example: invalid settings: invalid document filename",
        ),
    ];
    let home = home();
    for (index, (declarations, reason)) in cases.into_iter().enumerate() {
        let root = Ctx::root().unwrap();
        let views = vec![
            root.plugin(FileStoragePlugin::new(vec![home.clone()])),
            root.plugin(settings_part(0, vec![])),
            root.plugin(owner("test.declared", move |settings, ctx| {
                if index == 0 {
                    register_declared_checked(settings, ctx, mcp_declaration(), check_mcp)?;
                }
                for declaration in &declarations {
                    settings.register(ctx, declaration.clone())?;
                }
                Ok(())
            })),
        ];
        let error = wait_active(
            &root,
            &views,
            Duration::from_secs(5),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains(reason), "{error}");
        root.shutdown().await.unwrap();
    }
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn model_log_switch_starts_the_recorder() {
    let home = home();
    let root = Ctx::root().unwrap();
    let views = vec![
        root.plugin(FileStoragePlugin::new(vec![home.clone()])),
        root.plugin(settings_part(0, vec![])),
        root.plugin(
            dim_app_server::provider::model_log::ModelLogPlugin::new(
                &Names::copy(&dim_app_server::catalog(), &Build::default()),
                0,
            )
            .unwrap(),
        ),
    ];
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let settings = root.get::<Settings>().unwrap();
    let current = settings
        .read_user(
            ReadUser {
                source: "model-log".into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    assert_eq!(current.document, json!({"enabled": false}));
    settings
        .replace_user(
            ReplaceUser {
                source: "model-log".into(),
                scope: SettingsScope::User,
                expected_revision: current.revision,
                document: json!({"enabled": true}),
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    let recording = home.join("model-log").join("recordings.jsonl");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !recording.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the switch did not start the recorder"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let directory = std::fs::metadata(home.join("model-log")).unwrap();
        assert_eq!(directory.permissions().mode() & 0o777, 0o700);
        let file = std::fs::metadata(&recording).unwrap();
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn provider_identity_override_comes_from_the_settings_source() {
    let home = home();
    let root = Ctx::root().unwrap();
    let identity = dim_agent_aimux::ModelIdentity::new(None);
    let views = vec![
        root.plugin(FileStoragePlugin::new(vec![home.clone()])),
        root.plugin(settings_part(0, vec![])),
        root.plugin(ManagementMethodsPlugin::typed(&dim_app_server::catalog()).unwrap()),
        root.plugin(
            SettingsMethodsPlugin::new(&Names::copy(&dim_app_server::catalog(), &Build::default()))
                .unwrap(),
        ),
        root.plugin(
            dim_app_server::provider::settings::ProviderSettingsPlugin::new(
                &Names::copy(&dim_app_server::catalog(), &Build::default()),
                identity.clone(),
            )
            .unwrap(),
        ),
    ];
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let settings = root.get::<Settings>().unwrap();
    let listed = client_call(&root, "settings.sources", json!({}))
        .await
        .unwrap();
    let provider = listed["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|source| source["source"] == "provider")
        .unwrap_or_else(|| panic!("settings.sources lists provider: {listed}"));
    assert_eq!(provider["scopes"], json!(["user"]));
    assert_eq!(provider["userOnly"], json!(["/userAgent"]));
    let current = settings
        .read_user(
            ReadUser {
                source: "provider".into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    assert_eq!(
        current.document,
        json!({}),
        "the document starts with no override, so the built-in User-Agent applies"
    );
    settings
        .replace_user(
            ReplaceUser {
                source: "provider".into(),
                scope: SettingsScope::User,
                expected_revision: current.revision,
                document: json!({"userAgent": "private-client/7"}),
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while identity.user_agent() != "private-client/7" {
        assert!(
            std::time::Instant::now() < deadline,
            "the override was not published: {}",
            identity.user_agent()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let current = settings
        .read_user(
            ReadUser {
                source: "provider".into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    settings
        .replace_user(
            ReplaceUser {
                source: "provider".into(),
                scope: SettingsScope::User,
                expected_revision: current.revision,
                document: json!({}),
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while identity.user_agent().starts_with("private-client/") {
        assert!(
            std::time::Instant::now() < deadline,
            "clearing the setting falls back to the built-in identity: {}",
            identity.user_agent()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for refused in [
        json!({"userAgent": ""}),
        json!({"userAgent": "a".repeat(513)}),
        json!({"userAgent": "a\nb"}),
        json!({"userAgent": "dím/1.0"}),
    ] {
        let current = settings
            .read_user(
                ReadUser {
                    source: "provider".into(),
                    scope: SettingsScope::User,
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        let error = settings
            .replace_user(
                ReplaceUser {
                    source: "provider".into(),
                    scope: SettingsScope::User,
                    expected_revision: current.revision,
                    document: refused,
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, SettingsFaceError::InvalidDocument { .. }),
            "the schema refuses a value a request cannot carry: {error}"
        );
    }
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn client_settings_sources_lists_nothing_when_empty() {
    let home = home();
    let root = Ctx::root().unwrap();
    let views = client_sources(&home, &root);
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    assert_eq!(
        client_call(&root, "settings.sources", json!({}))
            .await
            .unwrap(),
        json!({
            "dialect": "https://json-schema.org/draft/2020-12/schema",
            "sources": [],
        })
    );
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn client_settings_sources_lists_a_registered_source_verbatim() {
    let home = home();
    let root = Ctx::root().unwrap();
    let mut views = client_sources(&home, &root);
    let owner = root.plugin(owner("test.sources-one", |settings, ctx| {
        settings.register(ctx, declaration("workflow"))?;
        Ok(())
    }));
    views.push(owner.clone());
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let expected = declaration("workflow");
    let reply = client_call(&root, "settings.sources", json!({}))
        .await
        .unwrap();
    assert_eq!(
        reply,
        json!({
            "dialect": "https://json-schema.org/draft/2020-12/schema",
            "sources": [{
                "source": "workflow",
                "schema": expected.schema,
                "scopes": ["user", "project"],
                "userOnly": ["/searchService"],
                "writeOnly": false,
            }],
        })
    );
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn client_settings_sources_carries_the_write_only_hint() {
    let home = home();
    let root = Ctx::root().unwrap();
    let mut views = client_sources(&home, &root);
    let owner = root.plugin(owner("test.sources-web", |settings, ctx| {
        settings.register(ctx, declaration("workflow"))?;
        settings.register(
            ctx,
            SourceDeclaration {
                source: "web".into(),
                user_file: "web.json".into(),
                project_file: None,
                schema: json!({
                    "type": "object",
                    "properties": {
                        "searchService": {
                            "type": "object",
                            "properties": {
                                "apiKey": {"type": "string", "writeOnly": true}
                            },
                            "required": ["apiKey"]
                        }
                    },
                    "additionalProperties": false
                }),
                user_only: vec![],
            },
        )?;
        Ok(())
    }));
    views.push(owner.clone());
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let reply = client_call(&root, "settings.sources", json!({}))
        .await
        .unwrap();
    let sources = reply["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2, "{reply}");
    let web = sources.iter().find(|item| item["source"] == "web").unwrap();
    assert_eq!(web["writeOnly"], true);
    assert_eq!(web["scopes"], json!(["user"]));
    assert_eq!(web["userOnly"], json!([]));
    let workflow = sources
        .iter()
        .find(|item| item["source"] == "workflow")
        .unwrap();
    assert_eq!(workflow["writeOnly"], false);
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn client_settings_sources_root_write_only_hints_without_hiding() {
    let home = home();
    let root = Ctx::root().unwrap();
    let mut views = client_sources(&home, &root);
    let owner = root.plugin(owner("test.sources-root-write-only", |settings, ctx| {
        settings.register(
            ctx,
            SourceDeclaration {
                source: "sealed".into(),
                user_file: "sealed.json".into(),
                project_file: None,
                schema: json!({
                    "type": "object",
                    "writeOnly": true,
                    "properties": {"token": {"type": "string"}},
                    "additionalProperties": false
                }),
                user_only: vec![],
            },
        )?;
        Ok(())
    }));
    views.push(owner.clone());
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let reply = client_call(&root, "settings.sources", json!({}))
        .await
        .unwrap();
    let item = &reply["sources"][0];
    assert_eq!(item["source"], "sealed", "{reply}");
    assert_eq!(item["writeOnly"], true, "{reply}");
    assert_eq!(item["userOnly"], json!([]), "{reply}");
    let settings = root.get::<Settings>().unwrap();
    settings
        .replace_user(
            ReplaceUser {
                source: "sealed".into(),
                scope: SettingsScope::User,
                expected_revision: "missing".into(),
                document: json!({"token": "t"}),
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    let view = settings
        .agent_read(
            ReadUser {
                source: "sealed".into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    assert_eq!(view.document, json!({"token": "t"}));
    assert!(view.write_only.is_empty(), "{:?}", view.write_only);
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn client_settings_sources_follows_registration_lifetime() {
    let home = home();
    let root = Ctx::root().unwrap();
    let mut views = client_sources(&home, &root);
    let owner = root.plugin(owner("test.sources-lifetime", |settings, ctx| {
        register_declared_checked(settings, ctx, mcp_declaration(), check_mcp)?;
        settings.register(ctx, declaration("declared"))?;
        Ok(())
    }));
    views.push(owner.clone());
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let reply = client_call(&root, "settings.sources", json!({}))
        .await
        .unwrap();
    let sources = reply["sources"].as_array().unwrap();
    let names: Vec<&str> = sources
        .iter()
        .map(|entry| entry["source"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["declared", "mcp"], "{reply}");
    let mcp_read = client_call(
        &root,
        "settings.read",
        json!({"source": "mcp", "scope": "user"}),
    )
    .await
    .unwrap();
    assert_eq!(mcp_read["document"], json!({"mcpServers": {}}));
    owner.dispose().await.unwrap();
    assert_eq!(
        client_call(&root, "settings.sources", json!({}))
            .await
            .unwrap(),
        json!({"dialect": "https://json-schema.org/draft/2020-12/schema", "sources": []})
    );
    let unregistered = client_call(
        &root,
        "settings.read",
        json!({"source": "declared", "scope": "user"}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        unregistered.data.unwrap().app_error,
        "settings_unknown_source"
    );
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn client_settings_sources_wire_hygiene() {
    let home = home();
    let root = Ctx::root().unwrap();
    let mut views = client_sources(&home, &root);
    let owner = root.plugin(owner("test.sources-hygiene", |settings, ctx| {
        settings.register(ctx, declaration("example"))?;
        Ok(())
    }));
    views.push(owner.clone());
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let reply = client_call(&root, "settings.sources", json!({}))
        .await
        .unwrap();
    let item = &reply["sources"][0];
    for member in ["userFile", "projectFile", "owner", "document"] {
        assert!(
            item.get(member).is_none(),
            "{member} must not be in the listing"
        );
    }
    let rejected = client_call(&root, "settings.sources", json!({"x": 1}))
        .await
        .unwrap_err();
    assert_eq!(rejected.code, -32602);
    assert_eq!(rejected.data.unwrap().app_error, "invalid_params");
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn client_settings_sources_lists_in_name_order() {
    let home = home();
    let root = Ctx::root().unwrap();
    let mut views = client_sources(&home, &root);
    let owner = root.plugin(owner("test.sources-order", |settings, ctx| {
        for source in ["zeta", "alpha", "echo"] {
            settings.register(ctx, declaration(source))?;
        }
        Ok(())
    }));
    views.push(owner.clone());
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let reply = client_call(&root, "settings.sources", json!({}))
        .await
        .unwrap();
    let names: Vec<_> = reply["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["source"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["alpha", "echo", "zeta"]);
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn owner_change_cancels_while_callback_is_waiting() {
    let home = home();
    let root = Ctx::root().unwrap();
    let owner_binding = Arc::new(std::sync::Mutex::new(None));
    let capture = owner_binding.clone();
    let views = vec![
        root.plugin(FileStoragePlugin::new(vec![home.clone()])),
        root.plugin(settings_part(0, vec![])),
        root.plugin(owner("test.change-cancel", move |settings, ctx| {
            let source = settings.register(ctx, declaration("example"))?;
            *capture.lock().unwrap() = Some(source);
            Ok(())
        })),
    ];
    let ready = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &ready)
        .await
        .unwrap();
    let source = owner_binding.lock().unwrap().take().unwrap();
    let settings = root.get::<Settings>().unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let hold = Arc::new(tokio::sync::Notify::new());
    let cancel = CancellationToken::new();

    let change_task = tokio::spawn({
        let settings = settings.clone();
        let source = source.clone();
        let entered = entered.clone();
        let hold = hold.clone();
        let cancel = cancel.clone();
        async move {
            settings
                .change(
                    Change {
                        source,
                        scope: SettingsScope::User,
                    },
                    move |_current| {
                        let entered = entered.clone();
                        let hold = hold.clone();
                        Box::pin(async move {
                            entered.notify_one();
                            hold.notified().await;
                            Ok(json!({"maxResults": 99}))
                        })
                    },
                    cancelled_on(&cancel),
                )
                .await
        }
    });

    entered.notified().await;
    cancel.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), change_task)
        .await
        .expect("cancelling a held callback returns promptly")
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(error, SettingsFaceError::Cancelled),
        "expected cancelled, got {error}"
    );
    let stored = settings
        .read(
            ReadSettings {
                source,
                scope: SettingsScope::User,
            },
            cancelled_on(&ready),
        )
        .await
        .unwrap();
    assert_eq!(stored, json!({"maxResults": 5}));
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn owner_change_retries_past_five_competing_client_saves() {
    let home = home();
    let root = Ctx::root().unwrap();
    let owner_binding = Arc::new(std::sync::Mutex::new(None));
    let capture = owner_binding.clone();
    let views = vec![
        root.plugin(FileStoragePlugin::new(vec![home.clone()])),
        root.plugin(settings_part(0, vec![])),
        root.plugin(owner("test.change-contention", move |settings, ctx| {
            let source = settings.register(ctx, declaration("example"))?;
            *capture.lock().unwrap() = Some(source);
            Ok(())
        })),
    ];
    let cancel = CancellationToken::new();
    wait_active(&root, &views, Duration::from_secs(5), &cancel)
        .await
        .unwrap();
    let source = owner_binding.lock().unwrap().take().unwrap();
    let settings = root.get::<Settings>().unwrap();

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let change_task = tokio::spawn({
        let settings = settings.clone();
        let source = source.clone();
        let entered = entered.clone();
        let release = release.clone();
        let attempts = attempts.clone();
        let cancel = cancel.clone();
        async move {
            settings
                .change(
                    Change {
                        source,
                        scope: SettingsScope::User,
                    },
                    move |current| {
                        let entered = entered.clone();
                        let release = release.clone();
                        attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Box::pin(async move {
                            entered.notify_one();
                            release.notified().await;
                            let next = current["maxResults"].as_u64().unwrap() + 1;
                            Ok(json!({"maxResults": next}))
                        })
                    },
                    cancelled_on(&cancel),
                )
                .await
        }
    });

    let mut revision = settings
        .read_user(
            ReadUser {
                source: "example".into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap()
        .revision;
    let stale_revision = revision.clone();
    for save in 1..=6u64 {
        entered.notified().await;
        let saved = settings
            .replace_user(
                ReplaceUser {
                    source: "example".into(),
                    scope: SettingsScope::User,
                    expected_revision: revision,
                    document: json!({"maxResults": 10 + save}),
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap();
        revision = saved.revision;
        release.notify_one();
    }
    entered.notified().await;
    release.notify_one();

    let updated = tokio::time::timeout(Duration::from_secs(5), change_task)
        .await
        .expect("owner change finishes once competing saves stop")
        .unwrap()
        .unwrap();
    assert_eq!(updated, json!({"maxResults": 17}));
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 7);

    let stale = settings
        .replace_user(
            ReplaceUser {
                source: "example".into(),
                scope: SettingsScope::User,
                expected_revision: stale_revision,
                document: json!({"maxResults": 99}),
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap_err();
    assert!(matches!(stale, SettingsFaceError::Conflict), "{stale}");
    root.shutdown().await.unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn client_settings_read_reports_settings_failed_on_damaged_file() {
    for native in [false, true] {
        let home = home();
        let root = Ctx::root().unwrap();
        let catalog = dim_app_server::catalog();
        let build = Build::default();
        let mut views = vec![root.plugin(FileStoragePlugin::new(vec![home.clone()]))];
        if native {
            views.push(root.plugin(SqliteStoragePlugin::new(home.join("settings.sqlite"))));
            views.push(root.plugin(native_settings_part(0, vec![])));
        } else {
            views.push(root.plugin(settings_part(0, vec![])));
        }
        views.push(root.plugin(ManagementMethodsPlugin::typed(&catalog).unwrap()));
        views
            .push(root.plugin(SettingsMethodsPlugin::new(&Names::copy(&catalog, &build)).unwrap()));
        views.push(root.plugin(owner("test.damaged-read", |settings, ctx| {
            settings.register(ctx, declaration("example"))?;
            Ok(())
        })));
        let cancel = CancellationToken::new();
        wait_active(&root, &views, Duration::from_secs(5), &cancel)
            .await
            .unwrap();

        for bad in [&b"{not json"[..], br#"{"maxResults": 0}"#] {
            fs::write(home.join("example.json"), bad).unwrap();
            let read_error = client_call(
                &root,
                "settings.read",
                json!({"source": "example", "scope": "user"}),
            )
            .await
            .unwrap_err();
            assert_eq!(read_error.code, -32000, "native={native}: {read_error:?}");
            assert_eq!(
                read_error.data.unwrap().app_error,
                "settings_failed",
                "native={native}"
            );

            let update_on_damaged = client_call(
                &root,
                "settings.update",
                json!({
                    "source": "example",
                    "scope": "user",
                    "expectedRevision": "missing",
                    "document": {"maxResults": 5}
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(
                update_on_damaged.code, -32000,
                "native={native}: {update_on_damaged:?}"
            );
            assert_eq!(
                update_on_damaged.data.unwrap().app_error,
                "settings_failed",
                "native={native}"
            );
        }

        fs::write(home.join("example.json"), br#"{"maxResults": 5}"#).unwrap();
        let current = client_call(
            &root,
            "settings.read",
            json!({"source": "example", "scope": "user"}),
        )
        .await
        .unwrap();
        let invalid_input = client_call(
            &root,
            "settings.update",
            json!({
                "source": "example",
                "scope": "user",
                "expectedRevision": current["revision"],
                "document": {"maxResults": 0}
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            invalid_input.code, -32602,
            "native={native}: {invalid_input:?}"
        );
        assert_eq!(
            invalid_input.data.unwrap().app_error,
            "invalid_params",
            "native={native}"
        );

        root.shutdown().await.unwrap();
        fs::remove_dir_all(home).unwrap();
    }
}

#[tokio::test]
async fn typed_replace_reports_storage_error_on_damaged_document_in_file_and_native_profiles() {
    #[derive(Clone, Default, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    struct ValidatedDoc {
        count: u32,
    }
    impl ValidatedDoc {
        fn declaration() -> SourceDeclaration {
            SourceDeclaration {
                source: "validated".into(),
                user_file: "validated.json".into(),
                project_file: None,
                schema: json!({
                    "type": "object",
                    "properties": { "count": { "type": "integer", "default": 1 } }
                }),
                user_only: Vec::new(),
            }
        }
        fn check(value: &Json) -> std::result::Result<(), &'static str> {
            let doc: ValidatedDoc =
                serde_json::from_value(value.clone()).map_err(|_| "bad validated json")?;
            if doc.count == 0 {
                Err("count must be positive")
            } else {
                Ok(())
            }
        }
    }

    for native in [false, true] {
        let home = home();
        let root = Ctx::root().unwrap();
        let mut views = vec![root.plugin(FileStoragePlugin::new(vec![home.clone()]))];
        if native {
            views.push(root.plugin(SqliteStoragePlugin::new(home.join("settings.sqlite"))));
            views.push(root.plugin(native_settings_part(0, vec![])));
        } else {
            views.push(root.plugin(settings_part(0, vec![])));
        }
        views.push(root.plugin(owner("test.damaged-typed", |settings, ctx| {
            register_declared_checked(settings, ctx, mcp_declaration(), check_mcp)?;
            register_declared_checked(
                settings,
                ctx,
                ValidatedDoc::declaration(),
                ValidatedDoc::check,
            )?;
            Ok(())
        })));
        let cancel = CancellationToken::new();
        wait_active(&root, &views, Duration::from_secs(5), &cancel)
            .await
            .unwrap();
        let settings = root.get::<Settings>().unwrap();

        fs::write(home.join("mcp.json"), b"{}").unwrap();
        let mcp_damaged = match replace_doc(
            &settings,
            "mcp",
            SettingsScope::User,
            "missing",
            dim_app_server::mcp::config::McpSettings::default(),
            &cancel,
        )
        .await
        {
            Err(error) => error,
            Ok(_) => panic!("native={native}: expected Storage for damaged mcp.json"),
        };
        assert!(
            matches!(mcp_damaged, SettingsError::Storage(_)),
            "native={native}: expected Storage for damaged mcp.json, got {mcp_damaged:?}"
        );

        let valid_mcp = dim_app_server::mcp::config::McpSettings::from_value(
            json!({"mcpServers": {"ok": {"command": "echo"}}}),
        )
        .unwrap();
        let entry = valid_mcp.get("ok").unwrap().clone();
        let mut bad_mcp = dim_app_server::mcp::config::McpSettings::default();
        bad_mcp.insert("", entry);
        let mcp_invalid = match replace_doc(
            &settings,
            "mcp",
            SettingsScope::User,
            "missing",
            bad_mcp,
            &cancel,
        )
        .await
        {
            Err(error) => error,
            Ok(_) => panic!("native={native}: expected DocumentShape for invalid MCP doc"),
        };
        assert!(
            matches!(mcp_invalid, SettingsError::Document(_)),
            "native={native}: expected DocumentShape for invalid submitted MCP doc, got {mcp_invalid:?}"
        );

        fs::write(home.join("validated.json"), br#"{"count": 0}"#).unwrap();
        let doc_damaged = replace_doc(
            &settings,
            "validated",
            SettingsScope::User,
            "missing",
            ValidatedDoc { count: 1 },
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(doc_damaged, SettingsError::Storage(_)),
            "native={native}: expected Storage for damaged validated.json, got {doc_damaged:?}"
        );

        let doc_invalid = replace_doc(
            &settings,
            "validated",
            SettingsScope::User,
            "missing",
            ValidatedDoc { count: 0 },
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(doc_invalid, SettingsError::Document(_)),
            "native={native}: expected Document for invalid submitted ValidatedDoc, got {doc_invalid:?}"
        );

        root.shutdown().await.unwrap();
        fs::remove_dir_all(home).unwrap();
    }
}
