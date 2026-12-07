//! Plugin-owned files under one host root: versioned text records and raw bytes.
//!
//! `pluginFiles` is a data face on [`PluginFiles`]. Each operation names a path
//! relative to the configured root; there is no scope or lease object. Text
//! transactions run through FileStorage's `update`, so the change runs under
//! the file's key and a `None` text writes nothing.
use dim_agent_capabilities::file_storage::{
    Bytes, EntryKind, FileError, FileStorage, PathRequest, Permissions, ReadRequest, RootRef,
    UpdateRequest, WriteRequest,
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    future::Future,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const FORMAT_VERSION: u32 = 1;

/// The largest file a whole-buffer operation accepts. 8 MiB bounds one
/// allocation and leaves room for both sides' copies; `write` and `read` page
/// without this limit.
pub const MAX_WHOLE_FILE_BYTES: usize = 8 * 1024 * 1024;
/// One page read, matching FileStorage's page size.
pub const PAGE_BYTES: u64 = 64 * 1024;
/// The largest inner text a record may hold; its envelope adds a few bytes.
pub const MAX_TEXT_RECORD_BYTES: usize = 16 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredFile {
    version: u32,
    text: String,
}

/// What one `withLock` change returns: the replacement text (`None` keeps the
/// file as it is) and the value the operation answers.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WithLockChange {
    pub text: Option<String>,
    pub value: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WithLock {
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Read {
    pub name: String,
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NameRequest {
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListRequest {
    pub prefix: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteRequestBytes {
    pub name: String,
    pub bytes: Bytes,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadReply {
    /// `None` when the file is absent.
    pub data: Option<Bytes>,
    pub size: u64,
    pub eof: bool,
}

/// One entry of a [`PluginFiles::list`] result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginFileEntry {
    /// The entry's path relative to the authorized root, ready to pass to
    /// another operation.
    pub name: String,
    /// What the entry is, without following links.
    pub kind: EntryKind,
}

/// Why a file operation did not run or did not commit.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize)]
#[serde(tag = "code", content = "message", rename_all = "snake_case")]
pub enum PluginFileError {
    #[error("the file store is closed")]
    Closed,
    #[error("the file operation was cancelled")]
    Cancelled,
    #[error("the file path is outside the authorized root")]
    InvalidPath,
    /// The file cannot be used by this operation and is left unchanged: not a
    /// version 1 text envelope for a text transaction, or larger than
    /// [`MAX_WHOLE_FILE_BYTES`] for a whole-buffer operation.
    #[error("the stored file cannot be used by this operation; it is left unchanged")]
    InvalidData,
    /// The change callback failed with `reason`; the file is unchanged.
    #[error("{message}")]
    Rejected { reason: String, message: String },
    /// The change was applied and visible, but its durability could not be
    /// confirmed.
    #[error("the file changed, but its durability could not be confirmed: {0}")]
    Unsynced(String),
    #[error("file operation failed: {0}")]
    Io(String),
}

impl From<rutis::host::CallError> for PluginFileError {
    fn from(error: rutis::host::CallError) -> Self {
        let reason = error
            .raw()
            .and_then(|raw| raw.downcast_ref::<rutis_bridge::session::Error>())
            .and_then(|thrown| thrown.code())
            .unwrap_or("Error")
            .to_owned();
        Self::Rejected {
            reason,
            message: error.message().to_owned(),
        }
    }
}

fn to_file_error(error: PluginFileError) -> FileError {
    match error {
        PluginFileError::Rejected { reason, message } => FileError::Rejected { reason, message },
        other => FileError::rejected("plugin_files", other.to_string()),
    }
}

fn file_error(error: FileError) -> PluginFileError {
    match error {
        FileError::Closed { .. } => PluginFileError::Closed,
        FileError::Cancelled { .. } => PluginFileError::Cancelled,
        FileError::Invalid { .. } => PluginFileError::InvalidPath,
        FileError::MissingParent { message } => PluginFileError::Io(message),
        FileError::TooLarge { .. } => PluginFileError::InvalidData,
        FileError::Rejected { reason, .. } if reason == "invalid_data" => {
            PluginFileError::InvalidData
        }
        FileError::Rejected { reason, message } => PluginFileError::Rejected { reason, message },
        FileError::Unsynced { message } => PluginFileError::Unsynced(message),
        FileError::Io { message } => PluginFileError::Io(message),
    }
}

/// The name of `leaf` under `prefix`, as these operations spell relative
/// names: the components the storage resolved, joined by `/`, with `leaf`
/// appended. The prefix is read component by component, so on Unix a
/// backslash stays part of a component and on Windows it separates; no
/// component can contain `/`, so a returned name always round-trips.
fn join_name(prefix: &Path, leaf: &str) -> String {
    let mut name = prefix
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_str()?),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if !name.is_empty() {
        name.push('/');
    }
    name.push_str(leaf);
    name
}

fn relative(name: &str) -> Result<PathBuf, PluginFileError> {
    if name.is_empty() {
        return Err(PluginFileError::InvalidPath);
    }
    let mut relative = PathBuf::new();
    for component in Path::new(name).components() {
        let Component::Normal(part) = component else {
            return Err(PluginFileError::InvalidPath);
        };
        relative.push(part);
    }
    Ok(relative)
}

fn encode_text(text: String) -> Vec<u8> {
    serde_json::to_vec(&StoredFile {
        version: FORMAT_VERSION,
        text,
    })
    .expect("text records contain only serializable fields")
}

fn decode_text(bytes: &[u8]) -> Result<String, PluginFileError> {
    match serde_json::from_slice::<StoredFile>(bytes) {
        Ok(StoredFile {
            version: FORMAT_VERSION,
            text,
        }) => Ok(text),
        _ => Err(PluginFileError::InvalidData),
    }
}

struct Files {
    storage: Arc<FileStorage>,
    root: usize,
    admission: Mutex<()>,
    stopping: CancellationToken,
    tasks: TaskTracker,
}

/// Plugin-owned files under the configured root.
pub struct PluginFiles(Arc<Files>);

impl PluginFiles {
    fn admittance(
        &self,
    ) -> Result<tokio_util::task::task_tracker::TaskTrackerToken, PluginFileError> {
        let _admission = self.0.admission.lock().unwrap();
        if self.0.stopping.is_cancelled() {
            return Err(PluginFileError::Closed);
        }
        Ok(self.0.tasks.token())
    }

    async fn base(&self) -> Result<PathBuf, PluginFileError> {
        let reply = self
            .0
            .storage
            .root_path(RootRef { root: self.0.root })
            .await
            .map_err(file_error)?;
        Ok(PathBuf::from(reply.path))
    }

    async fn path(&self, name: &str) -> Result<String, PluginFileError> {
        Ok(self
            .base()
            .await?
            .join(relative(name)?)
            .to_string_lossy()
            .into_owned())
    }

    /// Runs one operation after admission, so close waits for it.
    async fn run<T, F, Fut>(&self, operation: F) -> Result<T, PluginFileError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Files>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, PluginFileError>> + Send,
    {
        let owner = self.admittance()?;
        let files = self.0.clone();
        let task = self.0.tasks.spawn(async move {
            let _owner = owner;
            operation(files).await
        });
        task.await
            .unwrap_or_else(|error| Err(PluginFileError::Io(error.to_string())))
    }

    async fn quiesce(&self) {
        {
            let _admission = self.0.admission.lock().unwrap();
            self.0.stopping.cancel();
            self.0.tasks.close();
        }
        self.0.tasks.wait().await;
    }
}

#[rutis::service(name = "pluginFiles")]
impl PluginFiles {
    /// Runs `change` on the inner text of `name` under the file's key. A
    /// missing file passes `None`; the returned text replaces the record, and
    /// `None` keeps the file as it is. The answered value is the change's
    /// `value`.
    pub async fn with_lock<F>(
        &self,
        caller: &Ctx,
        request: WithLock,
        change: F,
    ) -> Result<Value, PluginFileError>
    where
        F: Fn(
                Option<String>,
            ) -> BoxFuture<'static, Result<Option<WithLockChange>, PluginFileError>>
            + Send
            + 'static,
    {
        let path = self.path(&request.name).await?;
        let caller = caller.clone();
        self.run(move |files| async move {
            let value = Arc::new(Mutex::new(Value::Null));
            let slot = value.clone();
            let change = Arc::new(Mutex::new(Some(change)));
            files
                .storage
                .update(&caller, UpdateRequest { path }, move |current| {
                    let change = change.lock().unwrap().take().expect("one withLock change");
                    let slot = slot.clone();
                    Box::pin(async move {
                        let text = match current {
                            None => None,
                            Some(data) => {
                                let bytes = data.decode().map_err(|error| {
                                    FileError::rejected("invalid_data", error.to_string())
                                })?;
                                Some(decode_text(&bytes).map_err(|_| {
                                    FileError::rejected(
                                        "invalid_data",
                                        "not a version 1 text record",
                                    )
                                })?)
                            }
                        };
                        let Some(mut next) = change(text).await.map_err(to_file_error)? else {
                            return Ok(None);
                        };
                        if next
                            .text
                            .as_ref()
                            .is_some_and(|text| text.len() > MAX_TEXT_RECORD_BYTES)
                        {
                            return Err(FileError::TooLarge {
                                message: "the text record exceeds 16 MiB".into(),
                            });
                        }
                        *slot.lock().unwrap() = next.value;
                        Ok(next.text.take().map(|text| Bytes::new(encode_text(text))))
                    })
                })
                .await
                .map_err(file_error)?;
            let value = value.lock().unwrap().clone();
            Ok(value)
        })
        .await
    }

    /// One page of `name`: at most 64 KiB from `offset`. An absent file
    /// answers `data: null`; `offset > size` is `invalid`.
    pub async fn read(&self, request: Read) -> Result<ReadReply, PluginFileError> {
        if request.length == 0 || request.length > PAGE_BYTES {
            return Err(PluginFileError::InvalidData);
        }
        let path = self.path(&request.name).await?;
        self.run(move |files| async move {
            let reply = files
                .storage
                .read(ReadRequest {
                    path,
                    offset: Some(request.offset),
                    length: Some(request.length),
                })
                .await
                .map_err(file_error)?;
            Ok(ReadReply {
                data: reply.data,
                size: reply.size,
                eof: reply.eof,
            })
        })
        .await
    }

    /// The whole bytes of `name`, or `None` when it is absent. Over
    /// [`MAX_WHOLE_FILE_BYTES`] fails with [`PluginFileError::InvalidData`].
    pub async fn read_bytes(&self, request: NameRequest) -> Result<Option<Bytes>, PluginFileError> {
        let path = self.path(&request.name).await?;
        self.run(move |files| async move {
            let reply = files
                .storage
                .read(ReadRequest {
                    path,
                    offset: None,
                    length: None,
                })
                .await
                .map_err(file_error)?;
            Ok(reply.data)
        })
        .await
    }

    /// Replaces `name` with `bytes`, at most [`MAX_WHOLE_FILE_BYTES`],
    /// atomically under the file's key.
    pub async fn replace_bytes(
        &self,
        caller: &Ctx,
        request: WriteRequestBytes,
    ) -> Result<(), PluginFileError> {
        let path = self.path(&request.name).await?;
        let bytes = request
            .bytes
            .decode()
            .map_err(|_| PluginFileError::InvalidData)?;
        if bytes.len() > MAX_WHOLE_FILE_BYTES {
            return Err(PluginFileError::InvalidData);
        }
        let caller = caller.clone();
        self.run(move |files| async move {
            let bytes = Arc::new(Mutex::new(Some(bytes)));
            files
                .storage
                .write(
                    &caller,
                    WriteRequest {
                        path,
                        permissions: Permissions::Private,
                    },
                    move || {
                        let bytes = Arc::new(bytes.clone());
                        Box::pin(async move { Ok(bytes.lock().unwrap().take().map(Bytes::new)) })
                    },
                )
                .await
                .map_err(file_error)?;
            Ok(())
        })
        .await
    }

    /// Replaces `name` with the chunks `source` yields, one at a time, under
    /// the file's key. No text envelope is involved.
    pub async fn write<F>(
        &self,
        caller: &Ctx,
        request: NameRequest,
        source: F,
    ) -> Result<(), PluginFileError>
    where
        F: Fn() -> BoxFuture<'static, Result<Option<Bytes>, PluginFileError>> + Send + 'static,
    {
        let path = self.path(&request.name).await?;
        let caller = caller.clone();
        self.run(move |files| async move {
            let source = source;
            files
                .storage
                .write(
                    &caller,
                    WriteRequest {
                        path,
                        permissions: Permissions::Private,
                    },
                    move || {
                        let source = source();
                        Box::pin(async move { source.await.map_err(to_file_error) })
                    },
                )
                .await
                .map_err(file_error)?;
            Ok(())
        })
        .await
    }

    /// Makes `name` an existing directory beneath the root, creating every
    /// missing parent, and answers its absolute path.
    pub async fn create_directory(&self, request: NameRequest) -> Result<String, PluginFileError> {
        let path = self.path(&request.name).await?;
        self.run(move |files| async move {
            files
                .storage
                .create_directory(PathRequest { path: path.clone() })
                .await
                .map_err(file_error)?;
            Ok(path)
        })
        .await
    }

    /// The entries directly under `prefix`, sorted by name and named relative
    /// to the root. One level; a directory entry is listed, not entered. An
    /// entry whose name is not UTF-8 is omitted, because these operations
    /// address names as strings.
    pub async fn list(
        &self,
        request: ListRequest,
    ) -> Result<Vec<PluginFileEntry>, PluginFileError> {
        let path = self.path(&request.prefix).await?;
        let prefix = request.prefix;
        self.run(move |files| async move {
            let listing = files
                .storage
                .list(PathRequest { path })
                .await
                .map_err(file_error)?;
            Ok(listing
                .entries
                .into_iter()
                .filter_map(|entry| {
                    Some(PluginFileEntry {
                        name: join_name(Path::new(&prefix), entry.name.to_str()?),
                        kind: entry.kind,
                    })
                })
                .collect())
        })
        .await
    }

    /// Removes `name`: a file, or a directory and everything beneath it.
    /// Waits for a writer's key until cancellation; an absent entry counts as
    /// removed.
    pub async fn remove(&self, caller: &Ctx, request: NameRequest) -> Result<(), PluginFileError> {
        let path = self.path(&request.name).await?;
        let caller = caller.clone();
        self.run(move |files| async move {
            files
                .storage
                .remove(
                    &caller,
                    dim_agent_capabilities::file_storage::RemoveTarget::Path { path },
                )
                .await
                .map_err(file_error)?;
            Ok(())
        })
        .await
    }
}

/// The composition root chooses the authorized root; JS cannot register roots.
#[derive(Clone)]
pub struct PluginFilesPlugin {
    root: usize,
    storage: Key<FileStorage>,
}
impl PluginFilesPlugin {
    pub fn new(names: &Names<'_>, root: usize) -> rutis::Result<Self> {
        Ok(Self {
            root,
            storage: names.key()?,
        })
    }
}
impl DynPlugin for PluginFilesPlugin {
    fn name(&self) -> &str {
        "PluginFiles"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.storage.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let storage = ctx.require_at(&self.storage)?;
            let files = Arc::new(Files {
                storage,
                root: self.root,
                admission: Mutex::new(()),
                stopping: CancellationToken::new(),
                tasks: TaskTracker::new(),
            });
            let service = Arc::new(PluginFiles(files));
            let owner = service.clone();
            ctx.effect(move || async move {
                owner.quiesce().await;
                Ok(())
            })?;
            ctx.provide_as::<PluginFiles>(service)?;
            Ok(Effect::Done)
        })
    }
}
