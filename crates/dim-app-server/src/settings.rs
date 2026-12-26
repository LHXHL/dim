use crate::storage::{
    ImportUser, ReplaceUser as StorageReplaceUser, SqliteStorage,
    UserDecision as StorageUserDecision, UserWriteError as StorageUserWriteError,
};
use dim_agent_capabilities::file_storage::{FileStorage, RootRef};
pub use dim_agent_capabilities::settings::{
    AgentDocument, AgentSet, AuthorizeProject, Change, DeclaredSource, DeclaredSources,
    DocumentCheck, ProjectAuthorized, ReadSettings, ReadUser, ReplaceUser, Result, Settings,
    SettingsChanged, SettingsEngine, SettingsError, SettingsFaceError, SettingsScope,
    SettingsSnapshot, SourceDeclaration, SourceId, project_authorizations, project_root,
    read_private, register_declared_checked, register_private_checked, release_project,
    replace_private, settings_changes,
};
use dim_agent_capabilities::settings::{
    ImportUserDocument, ReplaceUserDocument, UserDecision, UserDocument, UserSettingsStore,
    UserWriteError, make_settings,
};
use dim_agent_runtime::{AgentError, Names};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    result::Result as StdResult,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

struct SqliteUserStore(Arc<SqliteStorage>);

impl UserSettingsStore for SqliteUserStore {
    fn read_user(
        &self,
        source: String,
    ) -> BoxFuture<'static, std::result::Result<Option<UserDocument>, AgentError>> {
        let db = self.0.clone();
        Box::pin(async move {
            Ok(db.read_user(source).await?.map(|row| UserDocument {
                version: row.version,
                document: row.document,
            }))
        })
    }

    fn import_user_if_absent(
        &self,
        request: ImportUserDocument,
        cancel: CancellationToken,
        closing: CancellationToken,
    ) -> BoxFuture<'static, std::result::Result<UserDocument, AgentError>> {
        let db = self.0.clone();
        Box::pin(async move {
            let row = db
                .import_user_if_absent(
                    ImportUser {
                        source: request.source,
                        document: request.document,
                        imported_revision: request.imported_revision,
                    },
                    cancel,
                    closing,
                )
                .await?;
            Ok(UserDocument {
                version: row.version,
                document: row.document,
            })
        })
    }

    fn replace_user(
        &self,
        request: ReplaceUserDocument,
        cancel: CancellationToken,
        closing: CancellationToken,
    ) -> BoxFuture<'static, StdResult<StdResult<i64, UserWriteError>, AgentError>> {
        let db = self.0.clone();
        Box::pin(async move {
            let decision = match request.decision {
                UserDecision::Write { document } => StorageUserDecision::Write { document },
                UserDecision::Reject { field } => StorageUserDecision::Reject { field },
            };
            let result = db
                .replace_user(
                    StorageReplaceUser {
                        source: request.source,
                        expected_version: request.expected_version,
                        decision,
                    },
                    cancel,
                    closing,
                )
                .await?;
            Ok(result.map_err(|error| match error {
                StorageUserWriteError::Missing => UserWriteError::Missing,
                StorageUserWriteError::Conflict => UserWriteError::Conflict,
                StorageUserWriteError::Overflow => UserWriteError::Overflow,
                StorageUserWriteError::Rejected(field) => UserWriteError::Rejected(field),
            }))
        })
    }
}

#[derive(Clone)]
pub struct SettingsPlugin {
    home_root: usize,
    project_roots: Vec<usize>,
    projects: Arc<Mutex<BTreeMap<PathBuf, usize>>>,
    files: Key<FileStorage>,
    database: Option<Key<SqliteStorage>>,
}
impl SettingsPlugin {
    pub fn new(
        names: &Names<'_>,
        home_root: usize,
        project_roots: Vec<usize>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            home_root,
            project_roots,
            projects: Arc::new(Mutex::new(BTreeMap::new())),
            files: names.key()?,
            database: None,
        })
    }
    pub fn native(
        names: &Names<'_>,
        home_root: usize,
        project_roots: Vec<usize>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            database: Some(names.key()?),
            ..Self::new(names, home_root, project_roots)?
        })
    }
}
impl DynPlugin for SettingsPlugin {
    fn name(&self) -> &str {
        "Settings"
    }
    fn injects(&self) -> Vec<TypeKey> {
        let mut keys = vec![self.files.erase()];
        keys.extend(self.database.as_ref().map(Key::erase));
        keys
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let files = ctx.require_at(&self.files)?;
            let database = match &self.database {
                Some(key) => {
                    let db = ctx.require_at(key)?;
                    Some(Arc::new(SqliteUserStore(db)) as Arc<dyn UserSettingsStore>)
                }
                None => None,
            };
            for root in &self.project_roots {
                let path = files
                    .root_path(RootRef { root: *root })
                    .await
                    .map(|reply| PathBuf::from(reply.path))
                    .map_err(|error| {
                        rutis::Error::from(ErrorKind::PluginFailed(error.to_string().into()))
                    })?;
                self.projects.lock().unwrap().insert(path, *root);
            }
            let home = files
                .root_path(RootRef {
                    root: self.home_root,
                })
                .await
                .map(|reply| PathBuf::from(reply.path))
                .map_err(|error| {
                    rutis::Error::from(ErrorKind::PluginFailed(error.to_string().into()))
                })?;
            let engine =
                SettingsEngine::new(files, home, self.projects.clone(), database, ctx.clone());
            let owner = engine.clone();
            ctx.effect(move || async move {
                owner.shutdown().await;
                Ok(())
            })?;
            ctx.provide_as::<Settings>(Arc::new(make_settings(engine)))?;
            Ok(Effect::Done)
        })
    }
}
