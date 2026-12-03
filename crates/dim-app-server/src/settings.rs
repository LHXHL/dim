//! Business-owned documents with source-local persistence and CAS: Rust
//! `BusinessDocument` sources and JSON Schema sources, each registered by
//! the plugin that owns it (settings-service design).
mod declared;
mod native;
pub mod workflow_files;
pub use workflow_files::WorkflowFiles;
pub(crate) use workflow_files::WorkflowPackages;

use crate::storage::SqliteStorage;
use dim_agent_capabilities::file_storage::{
    AddRoot, Bytes, FileError, FileStorage, ReadRequest, RootRef, UpdateRequest,
};
use dim_agent_runtime::{Names, Registrations};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use rutis::{Ctx, Event};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    any::TypeId,
    collections::BTreeMap,
    marker::PhantomData,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use declared::Declared;
pub use declared::{
    AgentDocument, AgentSet, AuthorizeProject, Change, ChangeRejection, DeclaredSource,
    DeclaredSources, DocumentChange, DocumentCheck, LocalChange, Read, ReadUser, ReplaceUser,
    Settings, SourceDeclaration, SourceId,
};

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error(transparent)]
    Storage(FileError),
    #[error("invalid settings: {0}")]
    Invalid(&'static str),
    /// No source of this name and kind is registered now.
    #[error("unknown settings source")]
    UnknownSource,
    #[error("invalid settings scope: {0}")]
    InvalidScope(&'static str),
    /// A written document breaks its declared schema. The message names the
    /// instance path, never the value.
    #[error("invalid settings document: {0}")]
    Document(String),
    /// A document-shape refusal: the owner's static reason, which a client
    /// may see ([`SettingsError::reason`]), and the source position when
    /// the document was read from bytes. The Display keeps the text the
    /// same refusal had as [`SettingsError::Document`].
    #[error("invalid settings document: {reason}{position}", position = render_position(*position))]
    DocumentShape {
        reason: &'static str,
        position: Option<(usize, usize)>,
    },
    /// An owner write changes the user-only field at this JSON Pointer.
    #[error("settings field {0} is changed only by the user")]
    UserOnlyField(String),
    #[error("settings changed; read the current version before updating")]
    Conflict,
    #[error("settings service is closed")]
    Closed,
    #[error("settings operation cancelled")]
    Cancelled,
    #[error("settings persistence failed; read the current revision before retrying")]
    Persistence,
    #[error("settings worker failed: {0}")]
    Worker(#[from] tokio::task::JoinError),
    /// A source cannot be registered: its declaration is invalid, or its
    /// name or file is registered already.
    #[error("settings source {namespace}: {reason}")]
    Registration { namespace: String, reason: String },
    /// A source id names another row's registration.
    #[error("invalid settings source id")]
    InvalidSource,
    /// The owner's change refused the document. `code` is the owner's own
    /// reason and crosses as the wire `reason`.
    #[error("settings change was refused: {reason}")]
    Rejected { reason: String, message: String },
}
impl From<FileError> for SettingsError {
    fn from(error: FileError) -> Self {
        match error {
            FileError::Cancelled { .. } => Self::Cancelled,
            FileError::Closed { .. } => Self::Closed,
            FileError::Rejected { ref reason, .. } if reason == "conflict" => Self::Conflict,
            error => Self::Storage(error),
        }
    }
}
/// The ` at line L column C` suffix of a document-shape refusal, empty
/// when the document was already a parsed value.
fn render_position(position: Option<(usize, usize)>) -> String {
    match position {
        Some((line, column)) => format!(" at line {line} column {column}"),
        None => String::new(),
    }
}
impl SettingsError {
    /// A document-shape refusal: `reason` is the owner's static message,
    /// and `position` is where the document broke when it was read from
    /// bytes.
    pub const fn shape(reason: &'static str, position: Option<(usize, usize)>) -> Self {
        Self::DocumentShape { reason, position }
    }
    /// The static, credential-safe reason of a refusal (PluginManager A.2):
    /// `Invalid`'s message or a document-shape reason. `None` for every
    /// other error, `Document` included, whose text is arbitrary.
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Invalid(reason) => Some(*reason),
            Self::DocumentShape { reason, .. } => Some(*reason),
            _ => None,
        }
    }
}
pub type Result<T> = std::result::Result<T, SettingsError>;
impl SettingsError {
    /// The wire code of a failure (§6), for callers that forward it.
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::UnknownSource => "unknown_source",
            Self::InvalidSource => "invalid",
            Self::InvalidScope(_) => "invalid_scope",
            Self::Document(_)
            | Self::DocumentShape { .. }
            | Self::Invalid(_)
            | Self::Registration { .. } => "invalid_document",
            Self::UserOnlyField(_) => "user_only",
            Self::Conflict => "conflict",
            Self::Rejected { .. } => "rejected",
            Self::Storage(FileError::Unsynced { .. }) => "unsynced",
            Self::Closed => "closed",
            Self::Cancelled => "cancelled",
            Self::Storage(_) | Self::Persistence | Self::Worker(_) => "storage",
        }
    }
}

/// Declared in the capabilities crate, so listeners in any crate share the type.
pub use dim_agent_capabilities::settings::{SettingsChanged, SettingsScope, settings_changes};

/// A project directory newly authorized for project sources.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectAuthorized {
    /// The channel it is sent under ([`project_authorizations`]).
    #[serde(skip)]
    pub name: String,
    pub root: usize,
    pub cwd: PathBuf,
}
impl Event for ProjectAuthorized {
    const NAME: &'static str = "";
    type Value = ();
    fn name(&self) -> &str {
        &self.name
    }
}
/// The rutis channel of project authorizations.
pub fn project_authorizations() -> String {
    "settings/projects".to_owned()
}

pub trait BusinessDocument: Default + Serialize + DeserializeOwned + Send + Sync + 'static {
    const NAMESPACE: &'static str;
    const USER_FILE: &'static str;
    const PROJECT_FILE: Option<&'static str> = None;
    /// Decodes a document that exists. A source whose entries decode one by
    /// one overrides this; the default refuses the whole document.
    fn decode(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes)
            .map_err(|_| SettingsError::Invalid("invalid settings document"))
    }
    fn validate(&self) -> Result<()>;
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettingsSnapshot<D> {
    pub revision: String,
    pub document: D,
}

/// How one source's documents cross the persistence boundary, so Rust and
/// declared sources share the file and native paths, keyed by source name.
trait Format: Send + Sync + 'static {
    type Document: Serialize + Send + 'static;
    fn source(&self) -> &str;
    /// Decodes and checks a persisted document; `None` is a missing file.
    fn decode(&self, bytes: Option<&[u8]>) -> Result<Self::Document>;
}
struct Typed<D>(PhantomData<fn() -> D>);
impl<D: BusinessDocument> Format for Typed<D> {
    type Document = D;
    fn source(&self) -> &str {
        D::NAMESPACE
    }
    fn decode(&self, bytes: Option<&[u8]>) -> Result<D> {
        let document: D = match bytes {
            Some(bytes) => D::decode(bytes)?,
            None => D::default(),
        };
        document.validate()?;
        Ok(document)
    }
}
fn typed<D: BusinessDocument>() -> Arc<Typed<D>> {
    Arc::new(Typed(PhantomData))
}

/// A registered source: the fiber that registered it, its files and how its
/// documents are checked.
struct Source {
    owner: String,
    user_file: String,
    project_file: Option<String>,
    kind: Kind,
}
enum Kind {
    Rust(TypeId),
    Declared(Arc<Declared>),
}

/// The storage engine behind `settings` ([#2091](https://github.com/arcships/dim/issues/2091)):
/// registered documents, their files or their `user/<source>` rows, revisions
/// and the cwd → project-root table. `Settings` is the only way in.
pub(crate) struct SettingsEngine {
    files: Arc<FileStorage>,
    home: PathBuf,
    database: Option<Arc<SqliteStorage>>,
    native_publication: tokio::sync::Mutex<()>,
    projects: Arc<Mutex<BTreeMap<PathBuf, usize>>>,
    stopping: CancellationToken,
    gate: Mutex<()>,
    updates: TaskTracker,
    /// Settings' own plugin context, which emits change events.
    events: Ctx,
    /// The registered sources by name, each withdrawn when the plugin that
    /// registered it unloads; the documents stay where they are.
    sources: Arc<Registrations<Source>>,
    /// Holds a registration's file check and insertion together.
    registering: Mutex<()>,
}
impl SettingsEngine {
    /// Registers the Rust source `D` for as long as the plugin that owns
    /// `ctx` is loaded. A source name or file registered already fails.
    pub(crate) fn register<D: BusinessDocument>(&self, ctx: &Ctx) -> Result<SourceId> {
        let failed = |error: SettingsError| SettingsError::Registration {
            namespace: D::NAMESPACE.to_owned(),
            reason: error.to_string(),
        };
        validate_namespace(D::NAMESPACE).map_err(failed)?;
        validate_file(D::USER_FILE).map_err(failed)?;
        if let Some(file) = D::PROJECT_FILE {
            validate_file(file).map_err(failed)?;
        }
        self.insert(
            ctx,
            D::NAMESPACE,
            Source {
                owner: ctx.instance().to_string(),
                user_file: D::USER_FILE.into(),
                project_file: D::PROJECT_FILE.map(Into::into),
                kind: Kind::Rust(TypeId::of::<D>()),
            },
        )
    }
    /// [`SettingsEngine::register`] with the owner's rule beyond
    /// the schema: an in-process Rust owner whose document has a typed
    /// reader registers the reader's own decode, so an accepted write or
    /// import is always one the reader decodes (#2235 PR 1b). The check runs
    /// after the schema on every write and read.
    pub(crate) fn register_declared_checked(
        &self,
        ctx: &Ctx,
        declaration: SourceDeclaration,
        check: Option<declared::DocumentCheck>,
    ) -> Result<SourceId> {
        let source = declaration.source.clone();
        let declared = Declared::compile(declaration, check).map_err(|reason| {
            SettingsError::Registration {
                namespace: source.clone(),
                reason,
            }
        })?;
        let (user_file, project_file) = declared.files();
        self.insert(
            ctx,
            &source,
            Source {
                owner: ctx.instance().to_string(),
                user_file,
                project_file,
                kind: Kind::Declared(Arc::new(declared)),
            },
        )
    }
    /// Two sources sharing a name or a file would share a persisted document.
    fn insert(&self, ctx: &Ctx, name: &str, source: Source) -> Result<SourceId> {
        let _guard = self.registering.lock().unwrap();
        let taken = self.sources.get(name).is_some()
            || self.sources.all().iter().any(|other| {
                other.value.user_file == source.user_file
                    || (other.value.project_file.is_some()
                        && other.value.project_file == source.project_file)
            });
        let refused = |reason: String| SettingsError::Registration {
            namespace: name.to_owned(),
            reason,
        };
        if taken {
            return Err(refused("its name or file is registered already".into()));
        }
        self.sources
            .register(ctx, name, source)
            .map_err(|error| refused(error.to_string()))?;
        Ok(SourceId {
            instance: ctx.instance().to_string(),
            source: name.to_owned(),
        })
    }
    pub(crate) async fn authorize_project(
        self: &Arc<Self>,
        cwd: PathBuf,
        cancel: &CancellationToken,
    ) -> Result<usize> {
        if cwd.to_str().is_none() {
            return Err(SettingsError::Invalid("project cwd must be UTF-8"));
        }
        let task = {
            let _guard = self.gate.lock().unwrap();
            self.check_open(cancel)?;
            let owner = self.clone();
            let cancel = cancel.clone();
            self.updates.spawn(async move {
                let root = owner
                    .files
                    .add_root(AddRoot {
                        path: cwd.to_string_lossy().into_owned(),
                    })
                    .await?
                    .root;
                let _guard = owner.gate.lock().unwrap();
                owner.check_open(&cancel)?;
                if owner.projects.lock().unwrap().insert(cwd.clone(), root) != Some(root) {
                    owner.emit(ProjectAuthorized {
                        name: project_authorizations(),
                        root,
                        cwd,
                    });
                }
                Ok(root)
            })
        };
        task.await?
    }
    pub(crate) fn project_root(&self, cwd: &Path) -> Option<usize> {
        self.projects.lock().unwrap().get(cwd).copied()
    }
    pub(crate) fn project_path(&self, root: usize) -> Result<PathBuf> {
        self.projects
            .lock()
            .unwrap()
            .iter()
            .find(|(_, index)| **index == root)
            .map(|(path, _)| path.clone())
            .ok_or(SettingsError::Invalid("unauthorized project"))
    }
    pub(crate) fn project_sources(&self) -> Vec<(usize, PathBuf)> {
        self.projects
            .lock()
            .unwrap()
            .iter()
            .map(|(path, index)| (*index, path.clone()))
            .collect()
    }
    /// Releases the directory descriptor held for `cwd`'s authorized root. The
    /// authorization, its index and every path it produced stay: the next
    /// operation on that root opens the directory the path names then. A `cwd`
    /// this Service did not authorize is unchanged. The App Server releases
    /// only once no loaded Session uses the project; releasing earlier would
    /// still be correct, because a descriptor is reopened from its path, and
    /// would only cost that open.
    pub(crate) fn release_project(&self, cwd: &Path) {
        let root = self.projects.lock().unwrap().get(cwd).copied();
        if let Some(root) = root {
            dim_agent_capabilities::file_storage::release_root(&self.files, root);
        }
    }
    /// Announces a committed write on the source's channel. Callers hold the
    /// commit order (the gate or the native connection), so events follow it.
    fn publish(&self, source: &str, scope: SettingsScope, revision: &str) {
        self.emit(SettingsChanged {
            name: settings_changes(source),
            source: source.to_owned(),
            scope,
            revision: revision.to_owned(),
        });
    }
    /// The change is already committed; a refused announcement cannot undo it,
    /// so it is recorded rather than returned to the writer.
    fn emit<E: Event>(&self, event: E) {
        let name = event.name().to_owned();
        if let Err(error) = self.events.emit(event) {
            tracing::warn!(event = name, %error, "Settings change was not announced");
        }
    }
    fn path<D: BusinessDocument>(&self, scope: SettingsScope) -> Result<String> {
        let Some(registered) = self.sources.get(D::NAMESPACE) else {
            return Err(SettingsError::UnknownSource);
        };
        let rust = matches!(registered.value.kind, Kind::Rust(id) if id == TypeId::of::<D>());
        if !rust {
            return Err(SettingsError::UnknownSource);
        }
        self.locate(D::USER_FILE, D::PROJECT_FILE, scope)
    }
    fn locate(
        &self,
        user_file: &str,
        project_file: Option<&str>,
        scope: SettingsScope,
    ) -> Result<String> {
        let (directory, file) = match scope {
            SettingsScope::User => (self.home.clone(), user_file),
            SettingsScope::Project(root) => {
                let directory = self.project_path(root)?;
                let file =
                    project_file.ok_or(SettingsError::Invalid("document has no project source"))?;
                (directory, file)
            }
        };
        Ok(directory.join(file).to_string_lossy().into_owned())
    }
    fn check_open(&self, cancel: &CancellationToken) -> Result<()> {
        if self.stopping.is_cancelled() {
            Err(SettingsError::Closed)
        } else if cancel.is_cancelled() {
            Err(SettingsError::Cancelled)
        } else {
            Ok(())
        }
    }
    pub(crate) async fn read<D: BusinessDocument>(
        &self,
        scope: SettingsScope,
        cancel: &CancellationToken,
    ) -> Result<SettingsSnapshot<D>> {
        self.check_open(cancel)?;
        let path = self.path::<D>(scope)?;
        self.read_source(typed::<D>(), path, scope, cancel).await
    }
    /// A client's whole-document write of a typed source at the revision it
    /// read; a stale revision is `conflict`.
    pub(crate) async fn replace_typed_user<D: BusinessDocument>(
        self: &Arc<Self>,
        scope: SettingsScope,
        expected: &str,
        document: D,
        cancel: &CancellationToken,
    ) -> Result<SettingsSnapshot<D>> {
        document.validate()?;
        self.check_open(cancel)?;
        let path = self.path::<D>(scope)?;
        self.replace(
            typed::<D>(),
            path,
            scope,
            expected,
            document,
            |_, _| Ok(()),
            cancel,
        )
        .await
    }
    /// Applies `change` to the stored document and writes the result: the
    /// callback runs outside the commit order, and is run again when the
    /// stored document moved meanwhile, so an owner states a change and never
    /// a revision.
    pub(crate) async fn change<D: BusinessDocument>(
        self: &Arc<Self>,
        scope: SettingsScope,
        change: impl Fn(&D) -> Result<D>,
        cancel: &CancellationToken,
    ) -> Result<SettingsSnapshot<D>> {
        self.check_open(cancel)?;
        let path = self.path::<D>(scope)?;
        let format = typed::<D>();
        let mut attempts = 0;
        loop {
            let current = self
                .read_source(format.clone(), path.clone(), scope, cancel)
                .await?;
            let document = change(&current.document)?;
            document.validate()?;
            let written = self
                .replace(
                    format.clone(),
                    path.clone(),
                    scope,
                    &current.revision,
                    document,
                    |_, _| Ok(()),
                    cancel,
                )
                .await;
            match written {
                Err(SettingsError::Conflict) if attempts < CHANGE_ATTEMPTS => attempts += 1,
                written => return written,
            }
        }
    }
    async fn read_source<F: Format>(
        &self,
        format: Arc<F>,
        path: String,
        scope: SettingsScope,
        cancel: &CancellationToken,
    ) -> Result<SettingsSnapshot<F::Document>> {
        if scope == SettingsScope::User && self.database.is_some() {
            return self
                .native_read(format, path, cancel)
                .await
                .map(|(_, snapshot)| snapshot);
        }
        let reply = self
            .files
            .read(ReadRequest {
                path,
                offset: None,
                length: None,
            })
            .await?;
        let bytes = match reply.data {
            None => None,
            Some(data) => Some(data.decode()?),
        };
        snapshot(&*format, bytes.as_deref())
    }
    /// CAS on the revision. `check` sees the current and the new document
    /// under the file lease or at the expected native revision.
    #[expect(
        clippy::too_many_arguments,
        reason = "one parameter per part of the compare-and-set write"
    )]
    async fn replace<F: Format>(
        self: &Arc<Self>,
        format: Arc<F>,
        path: String,
        scope: SettingsScope,
        expected: &str,
        document: F::Document,
        check: impl FnOnce(&F::Document, &F::Document) -> Result<()> + Send + 'static,
        cancel: &CancellationToken,
    ) -> Result<SettingsSnapshot<F::Document>> {
        let task = {
            let _guard = self.gate.lock().unwrap();
            self.check_open(cancel)?;
            let owner = self.clone();
            let expected = expected.to_owned();
            let cancel = cancel.clone();
            self.updates.spawn(async move {
                if scope == SettingsScope::User && owner.database.is_some() {
                    return owner
                        .native_replace(format, path, expected, document, check, &cancel)
                        .await;
                }
                let stopping = owner.stopping.clone();
                let file = async move {
                    let check = std::sync::Mutex::new(Some(check));
                    let changed = format.clone();
                    let expected_for_change = expected.clone();
                    let document = std::sync::Mutex::new(Some(document));
                    let value = Arc::new(std::sync::Mutex::new(None));
                    let observed = value.clone();
                    let document_slot = Arc::new(std::sync::Mutex::new(None));
                    let written_document = document_slot.clone();
                    let outcome = owner
                        .files
                        .update(
                            UpdateRequest {
                                path,
                                claim_id: None,
                            },
                            move |current| {
                                let format = changed.clone();
                                let expected = expected_for_change.clone();
                                let document = document
                                    .lock()
                                    .unwrap()
                                    .take()
                                    .expect("the settings document is written once");
                                let check = check
                                    .lock()
                                    .unwrap()
                                    .take()
                                    .expect("the settings change runs once");
                                let value = value.clone();
                                let written_document = written_document.clone();
                                Box::pin(async move {
                                    let bytes = match current {
                                        None => None,
                                        Some(data) => Some(data.decode().map_err(|error| {
                                            FileError::rejected("invalid", error.to_string())
                                        })?),
                                    };
                                    let current =
                                        snapshot(&*format, bytes.as_deref()).map_err(|error| {
                                            FileError::rejected("invalid", error.to_string())
                                        })?;
                                    if current.revision != expected {
                                        return Err(FileError::rejected(
                                            "conflict",
                                            "settings changed before the update",
                                        ));
                                    }
                                    check(&current.document, &document).map_err(
                                        |error| match error {
                                            SettingsError::UserOnlyField(field) => {
                                                FileError::rejected("user_only_field", field)
                                            }
                                            error => {
                                                FileError::rejected("invalid", error.to_string())
                                            }
                                        },
                                    )?;
                                    let mut bytes =
                                        serde_json::to_vec_pretty(&document).map_err(|_| {
                                            FileError::rejected("invalid", "cannot encode settings")
                                        })?;
                                    bytes.push(b'\n');
                                    *value.lock().unwrap() = Some(revision(Some(&bytes)));
                                    *written_document.lock().unwrap() = Some(document);
                                    Ok(Some(Bytes::new(bytes)))
                                })
                            },
                        )
                        .await;
                    let revision = observed
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap_or_else(|| expected.clone());
                    match outcome {
                        Ok(_) => {
                            let document = document_slot
                                .lock()
                                .unwrap()
                                .take()
                                .expect("a written settings document");
                            owner.publish(format.source(), scope, &revision);
                            Ok(SettingsSnapshot { revision, document })
                        }
                        Err(FileError::Unsynced { .. }) => {
                            owner.publish(format.source(), scope, &revision);
                            Err(SettingsError::Storage(FileError::Unsynced {
                                message: "settings changed but durability could not be confirmed"
                                    .into(),
                            }))
                        }
                        Err(FileError::Rejected { reason, message })
                            if reason == "user_only_field" =>
                        {
                            Err(SettingsError::UserOnlyField(message))
                        }
                        Err(error) => Err(error.into()),
                    }
                };
                tokio::select! {
                    biased;
                    _ = stopping.cancelled() => Err(SettingsError::Closed),
                    _ = cancel.cancelled() => Err(SettingsError::Cancelled),
                    result = file => result,
                }
            })
        };
        task.await?
    }
}
/// How many times a `change` re-runs after the stored document moved before
/// the owner sees a conflict.
const CHANGE_ATTEMPTS: usize = 4;

/// The Rust spelling of a `BusinessDocument` source's `register`
/// (the contract appendix's `register_typed`): the document type is the
/// encoding, so the declaration carries no JSON Schema.
///
/// A source name or file registered already, or an invalid namespace or file,
/// fails the calling row's `apply`.
pub fn register_typed<D: BusinessDocument>(
    settings: &Settings,
    ctx: &Ctx,
) -> rutis::Result<SourceId> {
    settings
        .0
        .register::<D>(ctx)
        .map_err(|error| registration_failed(D::NAMESPACE, error.to_string()))
}

/// The Rust spelling of a JSON Schema source's `register`: the same operation
/// the wire serves, for an owner in this process.
pub fn register_declared(
    settings: &Settings,
    ctx: &Ctx,
    declaration: SourceDeclaration,
) -> rutis::Result<SourceId> {
    let source = declaration.source.clone();
    settings
        .0
        .register_declared_checked(ctx, declaration, None)
        .map_err(|error| registration_failed(&source, error.to_string()))
}

/// [`register_declared`] with the owner's rule beyond the schema, which runs
/// after the schema on every write and read.
pub fn register_declared_checked(
    settings: &Settings,
    ctx: &Ctx,
    declaration: SourceDeclaration,
    check: DocumentCheck,
) -> rutis::Result<SourceId> {
    let source = declaration.source.clone();
    settings
        .0
        .register_declared_checked(ctx, declaration, Some(check))
        .map_err(|error| registration_failed(&source, error.to_string()))
}

/// The owner's read of its own typed document, without a revision.
pub async fn read_typed<D: BusinessDocument>(
    settings: &Settings,
    scope: SettingsScope,
    cancel: &CancellationToken,
) -> Result<SettingsSnapshot<D>> {
    settings.0.read::<D>(scope, cancel).await
}

/// A client's whole-document write of a typed source at the revision it read.
pub async fn replace_typed<D: BusinessDocument>(
    settings: &Arc<Settings>,
    scope: SettingsScope,
    expected: &str,
    document: D,
    cancel: &CancellationToken,
) -> Result<SettingsSnapshot<D>> {
    settings
        .0
        .replace_typed_user(scope, expected, document, cancel)
        .await
}

/// The owner's read of a declared source it registered in its `apply`, by the
/// source name it declared.
pub async fn read_declared(
    settings: &Settings,
    source: &str,
    scope: SettingsScope,
    cancel: &CancellationToken,
) -> Result<SettingsSnapshot<Value>> {
    settings.0.read_user(source, scope, cancel).await
}

/// A client's draft read of a declared source, by name.
pub async fn read_user(
    settings: &Settings,
    source: &str,
    scope: SettingsScope,
    cancel: &CancellationToken,
) -> Result<SettingsSnapshot<Value>> {
    settings.0.read_user(source, scope, cancel).await
}

/// A client's whole-document write of a declared source at the revision it
/// read.
pub async fn replace_user(
    settings: &Arc<Settings>,
    source: &str,
    scope: SettingsScope,
    expected: &str,
    document: Value,
    cancel: &CancellationToken,
) -> Result<SettingsSnapshot<Value>> {
    settings
        .0
        .replace_user(source, scope, expected, document, cancel)
        .await
}

/// The owner's one change of its typed document: `change` is the current
/// document in, the next document out, and Settings serializes, validates and
/// retries the write.
pub async fn change_typed<D: BusinessDocument>(
    settings: &Arc<Settings>,
    scope: SettingsScope,
    change: impl Fn(&D) -> Result<D>,
    cancel: &CancellationToken,
) -> Result<SettingsSnapshot<D>> {
    settings.0.change::<D>(scope, change, cancel).await
}

/// The owner's change of a declared source: `change` states the next document
/// from the current one, and Settings serializes, validates and retries it.
pub async fn change_declared(
    settings: &Arc<Settings>,
    source: &str,
    scope: SettingsScope,
    change: impl Fn(&Value) -> std::result::Result<Value, ChangeRejection> + Send + Sync + 'static,
    cancel: &CancellationToken,
) -> Result<Value> {
    settings
        .0
        .change_declared(source, scope, Arc::new(LocalChange(change)), cancel)
        .await
        .map(|snapshot| snapshot.document)
}

/// The document an agent may read.
pub async fn agent_read(
    settings: &Settings,
    source: &str,
    scope: SettingsScope,
    cancel: &CancellationToken,
) -> Result<AgentDocument> {
    settings.0.agent_read(source, scope, cancel).await
}

/// Sets one member as an agent; user-only and `writeOnly` members are refused.
pub async fn agent_set(
    settings: &Arc<Settings>,
    source: &str,
    scope: SettingsScope,
    pointer: String,
    value: Value,
    cancel: &CancellationToken,
) -> Result<AgentDocument> {
    settings
        .0
        .agent_set(source, scope, pointer, value, cancel)
        .await
}

/// The declared sources of one row, or of every row when `instance` is none.
pub fn declared_sources(settings: &Settings, instance: Option<&str>) -> Vec<DeclaredSource> {
    settings.0.declared_sources(instance)
}

/// The authorized projects of this process generation.
pub fn authorized_projects(settings: &Settings) -> Vec<ProjectAuthorized> {
    settings
        .0
        .project_sources()
        .into_iter()
        .map(|(root, cwd)| ProjectAuthorized {
            name: project_authorizations(),
            root,
            cwd,
        })
        .collect()
}

/// Admits `cwd` as a project root and answers the number its scopes carry.
pub async fn authorize_project(
    settings: &Arc<Settings>,
    cwd: PathBuf,
    cancel: &CancellationToken,
) -> Result<usize> {
    settings.0.authorize_project(cwd, cancel).await
}

/// Releases the directory descriptor held for `cwd`'s authorized root.
pub fn release_project(settings: &Settings, cwd: &Path) {
    settings.0.release_project(cwd);
}

/// The number `cwd` was authorized with, when it was.
pub fn project_root(settings: &Settings, cwd: &Path) -> Option<usize> {
    settings.0.project_root(cwd)
}

/// The working directory a root number stands for, when it stands for one.
pub fn project_path(settings: &Settings, root: usize) -> Result<PathBuf> {
    settings.0.project_path(root)
}

fn registration_failed(source: &str, reason: String) -> rutis::Error {
    rutis::Error::from(ErrorKind::PluginFailed(
        format!("settings source {source}: {reason}").into(),
    ))
}
fn validate_namespace(value: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
    {
        return Err(SettingsError::Invalid("invalid document namespace"));
    }
    Ok(())
}
fn validate_file(value: &str) -> Result<()> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains(['/', '\\', '\0'])
        || Path::new(value).is_absolute()
    {
        return Err(SettingsError::Invalid("invalid document filename"));
    }
    Ok(())
}
fn revision(bytes: Option<&[u8]>) -> String {
    bytes.map_or_else(
        || "missing".into(),
        |bytes| format!("{:x}", Sha256::digest(bytes)),
    )
}
fn snapshot<F: Format>(format: &F, bytes: Option<&[u8]>) -> Result<SettingsSnapshot<F::Document>> {
    Ok(SettingsSnapshot {
        document: format.decode(bytes)?,
        revision: revision(bytes),
    })
}

#[derive(Clone)]
pub struct SettingsPlugin {
    home_root: usize,
    project_roots: Vec<usize>,
    projects: Arc<Mutex<BTreeMap<PathBuf, usize>>>,
    files: Key<FileStorage>,
    /// SqliteStorage only for the native profile.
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
                Some(key) => Some(ctx.require_at(key)?),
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
            let engine = Arc::new(SettingsEngine {
                files,
                home,
                database,
                native_publication: Default::default(),
                projects: self.projects.clone(),
                stopping: CancellationToken::new(),
                gate: Mutex::new(()),
                updates: TaskTracker::new(),
                events: ctx.clone(),
                sources: Arc::default(),
                registering: Mutex::new(()),
            });
            let owner = engine.clone();
            ctx.effect(move || async move {
                {
                    let _guard = owner.gate.lock().unwrap();
                    owner.stopping.cancel();
                    owner.updates.close();
                }
                owner.updates.wait().await;
                Ok(())
            })?;
            ctx.provide_as::<WorkflowFiles>(Arc::new(WorkflowFiles(engine.clone())))?;
            ctx.provide_as::<Settings>(Arc::new(Settings(engine)))?;
            Ok(Effect::Done)
        })
    }
}
