use super::{
    BlobError, BlobKind, BlobListPage, BlobMeta, BlobPutSource, BlobRange, BlobStore, BlobStream,
    SESSION_FILES_PREFIX, valid_blob_key, valid_blob_prefix, valid_blob_segment,
};
use dim_agent_capabilities::file_storage::{
    Bytes, EntryKind, FileError, FileStorage, ImportRequest, PAGE_LIMIT, PathRequest, Permissions,
    ReadRequest, RemoveTarget, RootRef, StatKind, WriteRequest,
};
use rutis::Ctx;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

const WRITE_CHUNK_BYTES: usize = 64 * 1024;

pub struct LocalFsBlobStore {
    ctx: Ctx,
    root: usize,
    session_files_dir: OsString,
}

impl LocalFsBlobStore {
    pub fn new(ctx: Ctx, root: usize, database_path: &Path) -> Self {
        let mut session_files_dir = database_path
            .file_name()
            .expect("the native store path names a file")
            .to_os_string();
        session_files_dir.push(".session-files");
        Self {
            ctx,
            root,
            session_files_dir,
        }
    }

    fn storage(&self) -> Result<Arc<FileStorage>, BlobError> {
        self.ctx.get::<FileStorage>().ok_or_else(|| {
            BlobError::Unavailable("the Session's resource node storage is unavailable".into())
        })
    }

    async fn root_dir(&self, storage: &FileStorage) -> Result<PathBuf, BlobError> {
        storage
            .root_path(RootRef { root: self.root })
            .await
            .map(|reply| PathBuf::from(reply.path))
            .map_err(map_file_error)
    }

    async fn resolve_session_file_entry(
        &self,
        storage: &FileStorage,
        file_id: &str,
    ) -> Result<(PathBuf, u64), BlobError> {
        let root = self.root_dir(storage).await?;
        let directory = root.join(&self.session_files_dir).join(file_id);
        let directory_request = || PathRequest {
            path: directory.to_string_lossy().into_owned(),
        };
        let entries = match storage.list(directory_request()).await {
            Ok(listing) => listing.entries,
            Err(failure) => {
                if matches!(
                    failure,
                    FileError::Cancelled { .. } | FileError::Closed { .. }
                ) {
                    return Err(map_file_error(failure));
                }
                if matches!(
                    storage.stat(directory_request()).await,
                    Ok(stat) if stat.kind == StatKind::Missing
                ) {
                    return Err(BlobError::Missing(failure.to_string()));
                }
                return Err(map_file_error(failure));
            }
        };
        if entries.is_empty() {
            return Err(BlobError::Missing("Session file is missing".into()));
        }
        let entry = entries
            .into_iter()
            .find(|entry| entry.kind == EntryKind::File)
            .ok_or_else(|| BlobError::Storage("Session file is missing".into()))?;
        let path = directory.join(entry.name.as_os());
        let stat = storage
            .stat(PathRequest {
                path: path.to_string_lossy().into_owned(),
            })
            .await
            .map_err(map_file_error)?;
        match stat.kind {
            StatKind::File => Ok((path, stat.size)),
            StatKind::Missing => Err(BlobError::Missing("Session file is missing".into())),
            _ => Err(BlobError::Storage("Session file is missing".into())),
        }
    }

    async fn resolve_key_for_read(
        &self,
        storage: &FileStorage,
        key: &str,
    ) -> Result<(PathBuf, u64), BlobError> {
        if !valid_blob_key(key) {
            return Err(BlobError::Storage(format!("invalid blob key: {key:?}")));
        }
        if let Some(rest) = key.strip_prefix(SESSION_FILES_PREFIX) {
            let mut segments = rest.split('/');
            let file_id = segments
                .next()
                .filter(|segment| valid_blob_segment(segment))
                .ok_or_else(|| BlobError::Storage(format!("invalid session file key: {key:?}")))?;
            if let Some(name) = segments.next() {
                if segments.next().is_some() || !valid_blob_segment(name) {
                    return Err(BlobError::Storage(format!(
                        "invalid session file key: {key:?}"
                    )));
                }
                let path = self
                    .root_dir(storage)
                    .await?
                    .join(&self.session_files_dir)
                    .join(file_id)
                    .join(name);
                let stat = storage
                    .stat(PathRequest {
                        path: path.to_string_lossy().into_owned(),
                    })
                    .await
                    .map_err(map_file_error)?;
                return match stat.kind {
                    StatKind::File => Ok((path, stat.size)),
                    StatKind::Missing => Err(BlobError::Missing("Session file is missing".into())),
                    _ => Err(BlobError::Storage("Session file is missing".into())),
                };
            }
            return self.resolve_session_file_entry(storage, file_id).await;
        }
        let path = self.root_dir(storage).await?.join(key);
        let stat = storage
            .stat(PathRequest {
                path: path.to_string_lossy().into_owned(),
            })
            .await
            .map_err(map_file_error)?;
        match stat.kind {
            StatKind::File => Ok((path, stat.size)),
            StatKind::Missing => Err(BlobError::Missing(format!("blob is missing: {key}"))),
            _ => Err(BlobError::Storage(format!(
                "blob path is not a file: {key}"
            ))),
        }
    }

    async fn path_for_key(&self, storage: &FileStorage, key: &str) -> Result<PathBuf, BlobError> {
        if !valid_blob_key(key) {
            return Err(BlobError::Storage(format!("invalid blob key: {key:?}")));
        }
        let root = self.root_dir(storage).await?;
        if let Some(rest) = key.strip_prefix(SESSION_FILES_PREFIX) {
            Ok(root.join(&self.session_files_dir).join(rest))
        } else {
            Ok(root.join(key))
        }
    }
}

fn map_file_error(failure: FileError) -> BlobError {
    match failure {
        FileError::Closed { .. } => {
            BlobError::Unavailable("the Session's resource node storage is unavailable".into())
        }
        FileError::Cancelled { .. } => BlobError::Cancelled("blob operation was cancelled".into()),
        other => BlobError::Storage(other.to_string()),
    }
}

#[async_trait::async_trait]
impl BlobStore for LocalFsBlobStore {
    fn kind(&self) -> BlobKind {
        BlobKind::LocalFs
    }

    fn is_available(&self) -> bool {
        self.ctx.get::<FileStorage>().is_some()
    }

    async fn put(
        &self,
        key: &str,
        source: BlobPutSource,
        cancel: &CancellationToken,
    ) -> Result<u64, BlobError> {
        if cancel.is_cancelled() {
            return Err(BlobError::Cancelled("blob put was cancelled".into()));
        }
        let storage = self.storage()?;
        let path = self.path_for_key(&storage, key).await?;
        if let Some(parent) = path.parent() {
            if let Some(grandparent) = parent.parent()
                && key.starts_with(SESSION_FILES_PREFIX)
            {
                storage
                    .create_directory(PathRequest {
                        path: grandparent.to_string_lossy().into_owned(),
                    })
                    .await
                    .map_err(map_file_error)?;
            }
            storage
                .create_directory(PathRequest {
                    path: parent.to_string_lossy().into_owned(),
                })
                .await
                .map_err(map_file_error)?;
        }
        let file = path.to_string_lossy().into_owned();
        match source {
            BlobPutSource::Bytes(content) => {
                let bytes = content.len() as u64;
                let content = Arc::new(std::sync::Mutex::new(content));
                let offset = Arc::new(std::sync::Mutex::new(0usize));
                FileStorage::write_with_cancel(
                    &storage,
                    cancel,
                    WriteRequest {
                        path: file,
                        permissions: Permissions::PrivateReadOnly,
                    },
                    move || {
                        let content = content.clone();
                        let offset = offset.clone();
                        Box::pin(async move {
                            let content = content.lock().unwrap();
                            let mut offset = offset.lock().unwrap();
                            if *offset >= content.len() {
                                return Ok(None);
                            }
                            let end = (*offset + WRITE_CHUNK_BYTES).min(content.len());
                            let chunk = Bytes::new(&content[*offset..end]);
                            *offset = end;
                            Ok(Some(chunk))
                        })
                    },
                )
                .await
                .map_err(map_file_error)?;
                Ok(bytes)
            }
            BlobPutSource::File {
                path: source_path,
                max_bytes,
            } => {
                let imported = FileStorage::import_with_cancel(
                    &storage,
                    cancel,
                    ImportRequest {
                        path: file,
                        source: source_path.to_string_lossy().into_owned(),
                        max_bytes,
                        permissions: Permissions::PrivateReadOnly,
                    },
                )
                .await
                .map_err(map_file_error)?;
                Ok(imported.size)
            }
        }
    }

    async fn head(&self, key: &str, cancel: &CancellationToken) -> Result<BlobMeta, BlobError> {
        if cancel.is_cancelled() {
            return Err(BlobError::Cancelled("blob head was cancelled".into()));
        }
        let storage = self.storage()?;
        let (_, size) = self.resolve_key_for_read(&storage, key).await?;
        Ok(BlobMeta { size })
    }

    async fn get_stream(
        &self,
        key: &str,
        cancel: &CancellationToken,
    ) -> Result<BlobStream, BlobError> {
        if cancel.is_cancelled() {
            return Err(BlobError::Cancelled("blob read was cancelled".into()));
        }
        let storage = self.storage()?;
        let (path, size) = self.resolve_key_for_read(&storage, key).await?;
        let path_text = path.to_string_lossy().into_owned();
        let cancel = cancel.clone();
        let stream = futures_util::stream::try_unfold(
            (storage, path_text, cancel, 0u64),
            |(storage, path_text, cancel, offset)| async move {
                if cancel.is_cancelled() {
                    return Err(BlobError::Cancelled("blob read was cancelled".into()));
                }
                let reply = storage
                    .read(ReadRequest {
                        path: path_text.clone(),
                        offset: Some(offset),
                        length: Some(PAGE_LIMIT),
                    })
                    .await
                    .map_err(map_file_error)?;
                let data = reply
                    .data
                    .ok_or_else(|| BlobError::Missing("Session file not found".into()))?;
                let chunk = data.decode().map_err(map_file_error)?;
                if chunk.is_empty() {
                    return Ok(None);
                }
                let next_offset = offset + chunk.len() as u64;
                Ok(Some((
                    bytes::Bytes::from(chunk),
                    (storage, path_text, cancel, next_offset),
                )))
            },
        );
        Ok(BlobStream {
            size,
            stream: Box::pin(stream),
        })
    }

    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<BlobRange, BlobError> {
        if cancel.is_cancelled() {
            return Err(BlobError::Cancelled("blob read was cancelled".into()));
        }
        let storage = self.storage()?;
        let (path, total_bytes) = self.resolve_key_for_read(&storage, key).await?;
        let target_len = length.map(|len| len.min(PAGE_LIMIT)).unwrap_or(PAGE_LIMIT);
        let reply = storage
            .read(ReadRequest {
                path: path.to_string_lossy().into_owned(),
                offset: Some(offset),
                length: Some(target_len),
            })
            .await
            .map_err(map_file_error)?;
        let data = reply
            .data
            .ok_or_else(|| BlobError::Missing("Session file not found".into()))?;
        let bytes = data.decode().map_err(map_file_error)?;
        Ok(BlobRange { bytes, total_bytes })
    }

    async fn delete(&self, key: &str, cancel: &CancellationToken) -> Result<(), BlobError> {
        self.delete_prefix(key, cancel).await
    }

    async fn list(
        &self,
        prefix: &str,
        cursor: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<BlobListPage, BlobError> {
        if cancel.is_cancelled() {
            return Err(BlobError::Cancelled("blob list was cancelled".into()));
        }
        if cursor.is_some() {
            return Ok(BlobListPage {
                keys: Vec::new(),
                next_cursor: None,
            });
        }
        if !valid_blob_prefix(prefix) {
            return Err(BlobError::Storage(format!(
                "invalid blob prefix: {prefix:?}"
            )));
        }
        let storage = self.storage()?;
        let root = self.root_dir(&storage).await?;
        let (directory, key_prefix) = if let Some(rest) = prefix.strip_prefix(SESSION_FILES_PREFIX)
        {
            let trimmed = rest.trim_end_matches('/');
            if trimmed.is_empty() {
                (
                    root.join(&self.session_files_dir),
                    SESSION_FILES_PREFIX.to_owned(),
                )
            } else {
                (
                    root.join(&self.session_files_dir).join(trimmed),
                    format!("{SESSION_FILES_PREFIX}{trimmed}/"),
                )
            }
        } else {
            let trimmed = prefix.trim_end_matches('/');
            if trimmed.is_empty() {
                (root, String::new())
            } else {
                (root.join(trimmed), format!("{trimmed}/"))
            }
        };
        let entries = match storage
            .list(PathRequest {
                path: directory.to_string_lossy().into_owned(),
            })
            .await
        {
            Ok(listing) => listing.entries,
            Err(FileError::MissingParent { .. }) => {
                return Ok(BlobListPage {
                    keys: Vec::new(),
                    next_cursor: None,
                });
            }
            Err(FileError::Io { ref message, .. })
                if message.contains("No such file or directory") =>
            {
                return Ok(BlobListPage {
                    keys: Vec::new(),
                    next_cursor: None,
                });
            }
            Err(failure) => return Err(map_file_error(failure)),
        };
        let mut keys = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Ok(name) = entry.name.into_os().into_string() {
                keys.push(format!("{key_prefix}{name}"));
            }
        }
        Ok(BlobListPage {
            keys,
            next_cursor: None,
        })
    }

    async fn delete_prefix(
        &self,
        prefix: &str,
        cancel: &CancellationToken,
    ) -> Result<(), BlobError> {
        if cancel.is_cancelled() {
            return Err(BlobError::Cancelled("blob delete was cancelled".into()));
        }
        let trimmed = prefix.trim_end_matches('/');
        if !valid_blob_key(trimmed) {
            return Err(BlobError::Storage(format!(
                "invalid blob delete target: {prefix:?}"
            )));
        }
        let storage = self.storage()?;
        let path = self.path_for_key(&storage, trimmed).await?;
        FileStorage::remove_with_cancel(
            &storage,
            cancel,
            RemoveTarget::Path {
                path: path.to_string_lossy().into_owned(),
            },
        )
        .await
        .map_err(map_file_error)
    }

    async fn resolve_local_path(&self, key: &str) -> Result<Option<PathBuf>, BlobError> {
        let storage = self.storage()?;
        self.path_for_key(&storage, key).await.map(Some)
    }
}
