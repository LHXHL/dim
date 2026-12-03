//! The `fsHost` data face: FileStorage's twelve operations.
//!
//! Every operation takes an absolute path inside an authorized root. Roots are
//! host values, not permissions. `claim`/`release` hold the published
//! `auth.json.lock` marker; `update` is the only operation that accepts a claim
//! id and runs under that claim without taking the marker again.
use super::{
    Claim, DirectoryEntry, EntryKind, FilePath, FileStat, FileStorage, FileStorageError,
    ReplacementMode, Result as StorageResult,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rutis::Ctx;
use rutis::host::BoxFuture;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// The whole-document read limit.
pub const WHOLE_LIMIT: u64 = 8 * 1024 * 1024;
/// The page read limit.
pub const PAGE_LIMIT: u64 = 64 * 1024;

/// Base64-encoded bytes on the wire. A JSON array would grow every byte into
/// its decimal digits; the contract keeps binary data one string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Bytes(String);

impl Bytes {
    pub fn new(bytes: impl AsRef<[u8]>) -> Self {
        Self(STANDARD.encode(bytes))
    }

    pub fn decode(&self) -> Result<Vec<u8>, FileError> {
        STANDARD
            .decode(&self.0)
            .map_err(|_| FileError::invalid("bytes are not base64"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Replacements preserve an existing file's mode unless asked otherwise.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Permissions {
    #[default]
    Preserve,
    Private,
    PrivateReadOnly,
}

impl Permissions {
    pub(crate) fn mode(self) -> ReplacementMode {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ReplacementMode::Native(match self {
                Self::Private => Some(std::fs::Permissions::from_mode(0o600)),
                Self::PrivateReadOnly => Some(std::fs::Permissions::from_mode(0o400)),
                Self::Preserve => None,
            })
        }
        #[cfg(not(unix))]
        match self {
            Self::PrivateReadOnly => ReplacementMode::ReadOnly,
            Self::Preserve | Self::Private => ReplacementMode::Native(None),
        }
    }
}

/// One directory entry's name as the filesystem stores it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name(OsString);

impl Name {
    pub fn new(name: impl Into<OsString>) -> Self {
        Self(name.into())
    }

    pub fn as_os(&self) -> &OsStr {
        &self.0
    }

    pub fn to_str(&self) -> Option<&str> {
        self.0.to_str()
    }

    pub fn into_os(self) -> OsString {
        self.0
    }
}

impl Serialize for Name {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        crate::os_string::serialize(&self.0, serializer)
    }
}

impl<'de> Deserialize<'de> for Name {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(crate::os_string::deserialize(deserializer)?))
    }
}

/// One entry of a listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: Name,
    pub kind: EntryKind,
}

/// What `stat` answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stat {
    pub kind: StatKind,
    /// The file's size; zero for every other kind.
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatKind {
    File,
    Directory,
    Other,
    Missing,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadReply {
    /// `None` when nothing exists at the path.
    pub data: Option<Bytes>,
    pub size: u64,
    pub eof: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Written {
    pub size: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Updated {
    pub applied: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddedRoot {
    pub root: usize,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootPathReply {
    pub path: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub entries: Vec<Entry>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Claimed {
    pub claim_id: Uuid,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddRoot {
    pub path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RootRef {
    pub root: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PathRequest {
    pub path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadRequest {
    pub path: String,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub length: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteRequest {
    pub path: String,
    #[serde(default)]
    pub permissions: Permissions,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportRequest {
    pub path: String,
    pub source: String,
    pub max_bytes: u64,
    #[serde(default)]
    pub permissions: Permissions,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateRequest {
    pub path: String,
    #[serde(default)]
    pub claim_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum RemoveTarget {
    Path { path: String },
    Entry { parent: String, name: Name },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaimRequest {
    pub path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseRequest {
    pub claim_id: Uuid,
}

/// The eight failure kinds of the face. `Rejected` carries the code the
/// failing callback threw.
#[derive(Clone, Debug, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum FileError {
    #[error("{message}")]
    Invalid { message: String },
    #[error("{message}")]
    MissingParent { message: String },
    #[error("{message}")]
    TooLarge { message: String },
    #[error("{message}")]
    Rejected { reason: String, message: String },
    #[error("{message}")]
    Io { message: String },
    #[error("{message}")]
    Unsynced { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    Closed { message: String },
}

impl FileError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid {
            message: message.into(),
        }
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Self::TooLarge {
            message: message.into(),
        }
    }

    pub fn cancelled() -> Self {
        Self::Cancelled {
            message: "the file operation was cancelled before commit".into(),
        }
    }

    pub fn rejected(reason: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Rejected {
            reason: reason.into(),
            message: message.into(),
        }
    }
}

impl From<FileStorageError> for FileError {
    fn from(error: FileStorageError) -> Self {
        match error {
            FileStorageError::InvalidPath(message) => Self::invalid(message),
            FileStorageError::Closed => Self::Closed {
                message: "file storage is closed".into(),
            },
            FileStorageError::Cancelled => Self::cancelled(),
            FileStorageError::Locked => Self::rejected("conflict", "the file is held"),
            FileStorageError::Unsupported => Self::Io {
                message: "file storage requires a Unix or Windows host".into(),
            },
            FileStorageError::Io(error)
                if error
                    .get_ref()
                    .is_some_and(|cause| cause.is::<super::ReadLimitExceeded>()) =>
            {
                Self::too_large(error.to_string())
            }
            FileStorageError::Io(error) => Self::Io {
                message: error.to_string(),
            },
            FileStorageError::Worker(error) => Self::Io {
                message: error.to_string(),
            },
            FileStorageError::Cleanup { operation, .. } => Self::from(*operation),
            FileStorageError::Release(errors) => Self::Io {
                message: format!("file lock cleanup: {errors:?}"),
            },
            FileStorageError::Unsynced(error) => Self::Unsynced {
                message: error.to_string(),
            },
        }
    }
}

impl From<std::io::Error> for FileError {
    fn from(error: std::io::Error) -> Self {
        Self::Io {
            message: error.to_string(),
        }
    }
}

impl From<tokio::task::JoinError> for FileError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::Io {
            message: error.to_string(),
        }
    }
}

impl From<rutis::host::CallError> for FileError {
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

/// A held physical lock and the file it locks.
struct Held {
    parent: std::fs::File,
    name: OsString,
    _lock: super::PhysicalLock,
}

impl FileStorage {
    async fn open_parent(
        &self,
        path: &FilePath,
        cancel: &CancellationToken,
    ) -> StorageResult<(super::Operation, std::fs::File, OsString)> {
        self.locate(path, cancel).await
    }

    /// Waits for the file's key or marker. There is no fixed bound: the
    /// caller ends the wait by cancelling.
    async fn hold(
        &self,
        parent: std::fs::File,
        name: OsString,
        cancel: &CancellationToken,
    ) -> StorageResult<Held> {
        loop {
            if cancel.is_cancelled() {
                return Err(FileStorageError::Cancelled);
            }
            let owner = self.owner()?;
            let attempt = parent.try_clone().map_err(FileStorageError::from)?;
            let wanted = name.clone();
            let held = tokio::task::spawn_blocking(move || {
                super::physical_lock(&attempt, &wanted, &owner)
            })
            .await?;
            match held {
                Ok((name, lock)) => {
                    return Ok(Held {
                        parent,
                        name,
                        _lock: lock,
                    });
                }
                Err(FileStorageError::Locked) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Replaces the locked file with what `source` yields. The source is
    /// pulled after the key is held, so it sees the state it updates.
    async fn replace_stream<F>(
        &self,
        held: &Held,
        mode: ReplacementMode,
        cancel: &CancellationToken,
        mut source: F,
    ) -> Result<u64, FileError>
    where
        F: FnMut() -> BoxFuture<'static, Result<Option<Bytes>, FileError>>,
    {
        let owner = self.owner()?;
        let permissions = match mode {
            ReplacementMode::Native(permissions) => {
                permissions.or(super::native::permissions(&held.parent, &held.name)?)
            }
            #[cfg(not(unix))]
            ReplacementMode::ReadOnly => super::native::permissions(&held.parent, &held.name)?,
        };
        let parent = held.parent.try_clone()?;
        let name = held.name.clone();
        let creating = permissions.clone();
        let (temporary, mut temp) = tokio::task::spawn_blocking(move || {
            super::create_temporary(&parent, &name, creating.as_ref())
        })
        .await??;
        let committing = temporary.try_clone()?;
        let mut size = 0u64;
        let result: Result<(), FileError> = async {
            loop {
                if cancel.is_cancelled() {
                    return Err(FileError::cancelled());
                }
                let Some(chunk) = source().await? else {
                    break;
                };
                let bytes = chunk.decode()?;
                if bytes.len() as u64 > WHOLE_LIMIT {
                    return Err(FileError::too_large("a source chunk exceeds 8 MiB"));
                }
                size += bytes.len() as u64;
                temp = tokio::task::spawn_blocking(move || {
                    temp.write_all(&bytes)?;
                    Ok::<_, std::io::Error>(temp)
                })
                .await??;
            }
            let parent = held.parent.try_clone()?;
            let name = held.name.clone();
            let owner = owner.clone();
            let cancel = cancel.clone();
            let committing = committing.try_clone()?;
            tokio::task::spawn_blocking(move || {
                if let Some(permissions) = permissions {
                    temp.set_permissions(permissions)?;
                }
                temp.sync_all()?;
                owner.check(&cancel)?;
                super::native::replace(&temp, &committing, &name, &parent, &name)?;
                super::native::sync_replacement(&temp, &committing, &parent)
                    .map_err(FileStorageError::Unsynced)
            })
            .await??;
            Ok(())
        }
        .await;
        if result
            .as_ref()
            .is_err_and(|error| !matches!(error, FileError::Unsynced { .. }))
            && let Err(cleanup) = super::native::remove(&temporary, &held.name)
            && cleanup.kind() != std::io::ErrorKind::NotFound
        {
            let message = result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_default();
            return Err(FileError::Io {
                message: format!("{message}; temporary file cleanup: {cleanup}"),
            });
        }
        result?;
        Ok(size)
    }

    async fn release_claim(&self, id: Uuid) -> StorageResult<()> {
        let claim = {
            let state = self.state.lock().unwrap();
            state
                .claims
                .get(&id)
                .cloned()
                .ok_or(FileStorageError::InvalidPath("unknown claim id"))?
        };
        let _gate = claim.gate.lock().await;
        {
            let mut state = self.state.lock().unwrap();
            state.claims.remove(&id);
        }
        let marker = claim.marker.lock().unwrap().take();
        if let Some(marker) = marker {
            super::release_account(&claim.parent, &marker, Some(&claim.nonce))?;
        }
        Ok(())
    }

    /// Reads the claim's marker and answers whether it still carries this
    /// claim's nonce.
    fn claim_held(&self, claim: &Claim) -> Result<(), FileError> {
        let name = OsString::from("auth.json.lock");
        let mut current = super::native::read_account_file(&claim.parent, &name)?;
        let mut observed = Vec::new();
        (&mut current)
            .take(claim.nonce.len() as u64 + 1)
            .read_to_end(&mut observed)?;
        if observed != claim.nonce {
            return Err(FileError::rejected(
                "claim-lost",
                "the account claim was lost",
            ));
        }
        Ok(())
    }
}

#[rutis::service(name = "fsHost")]
impl FileStorage {
    /// Registers the host's absolute directory as a root and answers its
    /// append-only index.
    pub async fn add_root(&self, request: AddRoot) -> Result<AddedRoot, FileError> {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let root = self.register_root(request.path.into(), &cancel).await?;
        Ok(AddedRoot { root })
    }

    /// The absolute path of an authorized root.
    pub async fn root_path(&self, request: RootRef) -> Result<RootPathReply, FileError> {
        let path = self.root_path_of(request.root)?;
        Ok(RootPathReply {
            path: path
                .to_str()
                .ok_or_else(|| FileError::invalid("the root path is not text"))?
                .to_owned(),
        })
    }

    /// What exists at `path`, without following links.
    pub async fn stat(&self, request: PathRequest) -> Result<Stat, FileError> {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let path = self.resolve(Path::new(&request.path))?;
        let relative = path.relative.clone();
        let reply = self
            .run(&path, &cancel, move |root, _, _, _| {
                let (parent, name) = match super::native::parent(root, &relative) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(FileStat::Missing);
                    }
                    result => result?,
                };
                super::native::file_stat(&parent, &name)
            })
            .await?;
        Ok(match reply {
            FileStat::File { size } => Stat {
                kind: StatKind::File,
                size,
            },
            FileStat::Directory => Stat {
                kind: StatKind::Directory,
                size: 0,
            },
            FileStat::Other => Stat {
                kind: StatKind::Other,
                size: 0,
            },
            FileStat::Missing => Stat {
                kind: StatKind::Missing,
                size: 0,
            },
        })
    }

    /// Reads a whole document, capped at 8 MiB, or one 64 KiB page when
    /// `offset` and `length` are both given. `offset == size` is an empty
    /// last page; `offset > size` is `invalid`.
    pub async fn read(&self, request: ReadRequest) -> Result<ReadReply, FileError> {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let path = self.resolve(Path::new(&request.path))?;
        let relative = path.relative.clone();
        let reply = self
            .run(&path, &cancel, move |root, _, _, _| {
                let (parent, name) = match super::native::parent(root, &relative) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(ReadReply {
                            data: None,
                            size: 0,
                            eof: true,
                        });
                    }
                    result => result?,
                };
                let mut file = match super::native::read_user_file(&parent, &name) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(ReadReply {
                            data: None,
                            size: 0,
                            eof: true,
                        });
                    }
                    result => result?,
                };
                let size = file.metadata()?.len();
                let (offset, length) = match (request.offset, request.length) {
                    (None, None) => {
                        if size > WHOLE_LIMIT {
                            return Err(FileStorageError::Io(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                super::ReadLimitExceeded,
                            )));
                        }
                        (0, size)
                    }
                    (Some(offset), Some(length)) => {
                        if length > PAGE_LIMIT {
                            return Err(FileStorageError::InvalidPath("a page is at most 64 KiB"));
                        }
                        if offset > size {
                            return Err(FileStorageError::InvalidPath(
                                "the offset is past the end of the file",
                            ));
                        }
                        (offset, length)
                    }
                    _ => {
                        return Err(FileStorageError::InvalidPath(
                            "offset and length come together",
                        ));
                    }
                };
                let length = length.min(size - offset);
                let mut data = vec![0; length as usize];
                file.seek(SeekFrom::Start(offset))?;
                file.read_exact(&mut data)?;
                Ok(ReadReply {
                    data: Some(Bytes::new(data)),
                    size,
                    eof: offset + length >= size,
                })
            })
            .await?;
        Ok(reply)
    }

    /// Replaces `path` with the chunks `source` yields, one chunk at a time,
    /// under the file's key. A failing or cancelled source leaves the target
    /// as it was and removes the temporary file.
    pub async fn write<F>(&self, request: WriteRequest, source: F) -> Result<Written, FileError>
    where
        F: Fn() -> BoxFuture<'static, Result<Option<Bytes>, FileError>>,
    {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let path = self.resolve(Path::new(&request.path))?;
        let (_operation, parent, name) = self.open_parent(&path, &cancel).await?;
        let held = self.hold(parent, name, &cancel).await?;
        let source = source;
        let size = self
            .replace_stream(&held, request.permissions.mode(), &cancel, move || source())
            .await?;
        Ok(Written { size })
    }

    /// Copies a host regular file into `path`, atomically.
    pub async fn import(&self, request: ImportRequest) -> Result<Written, FileError> {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let path = self.resolve(Path::new(&request.path))?;
        let (_operation, parent, name) = self.open_parent(&path, &cancel).await?;
        let held = self.hold(parent, name, &cancel).await?;
        let source = open_source(&request.source, request.max_bytes).await?;
        let size = self
            .replace_stream(&held, request.permissions.mode(), &cancel, move || {
                let source = source.clone();
                Box::pin(async move { next_chunk(source).await })
            })
            .await?;
        Ok(Written { size })
    }

    /// Reads the current content under the file's key, lets `change` decide
    /// the next content, and writes it back atomically. `change` returning
    /// `None` writes nothing. With `claim_id`, the call runs under that claim
    /// without taking the marker again.
    pub async fn update<F>(&self, request: UpdateRequest, change: F) -> Result<Updated, FileError>
    where
        F: Fn(Option<Bytes>) -> BoxFuture<'static, Result<Option<Bytes>, FileError>>,
    {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let path = self.resolve(Path::new(&request.path))?;
        match request.claim_id {
            Some(id) => {
                let claim = {
                    let state = self.state.lock().unwrap();
                    state
                        .claims
                        .get(&id)
                        .cloned()
                        .ok_or_else(|| FileError::invalid("unknown claim id"))?
                };
                if claim.path != path {
                    return Err(FileError::invalid("the claim holds another path"));
                }
                let _gate = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(FileError::cancelled()),
                    gate = claim.gate.lock() => gate,
                };
                self.claim_held(&claim)?;
                match self
                    .update_under(&claim.parent, &claim.name, &cancel, &change)
                    .await?
                {
                    Some(()) => Ok(Updated { applied: true }),
                    None => Ok(Updated { applied: false }),
                }
            }
            None => {
                let (_operation, parent, name) = self.open_parent(&path, &cancel).await?;
                let held = self.hold(parent, name, &cancel).await?;
                match self
                    .update_under(&held.parent, &held.name, &cancel, &change)
                    .await?
                {
                    Some(()) => Ok(Updated { applied: true }),
                    None => Ok(Updated { applied: false }),
                }
            }
        }
    }

    /// Creates `path` and every missing parent beneath its root.
    pub async fn create_directory(&self, request: PathRequest) -> Result<(), FileError> {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let path = self.resolve(Path::new(&request.path))?;
        self.create_directories(&path, &cancel).await?;
        Ok(())
    }

    /// Lists a directory, sorted by name, without this module's resources.
    pub async fn list(&self, request: PathRequest) -> Result<Listing, FileError> {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let path = self.resolve(Path::new(&request.path))?;
        let entries = self.list_path(&path, &cancel).await?;
        Ok(Listing {
            entries: entries
                .into_iter()
                .map(|DirectoryEntry { name, kind }| Entry {
                    name: Name(name),
                    kind,
                })
                .collect(),
        })
    }

    /// Removes one entry, a tree for a directory. Waits for a writer's key;
    /// cancellation ends the wait with `cancelled`. An absent entry counts as
    /// removed.
    pub async fn remove(&self, request: RemoveTarget) -> Result<(), FileError> {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let path = match request {
            RemoveTarget::Path { path } => self.resolve(Path::new(&path))?,
            RemoveTarget::Entry { parent, name } => {
                let name = name.as_os();
                let mut components = Path::new(name).components();
                if components.next() != Some(std::path::Component::Normal(name))
                    || components.next().is_some()
                {
                    return Err(FileError::invalid("expected a single directory entry name"));
                }
                let parent = self.resolve(Path::new(&parent))?;
                self.path(parent.root, parent.relative.join(name))?
            }
        };
        self.remove_path(&path, &cancel).await?;
        Ok(())
    }

    /// Holds the published `auth.json.lock` marker for the calling row.
    pub async fn claim(&self, caller: &Ctx, request: ClaimRequest) -> Result<Claimed, FileError> {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let path = self.resolve(Path::new(&request.path))?;
        let (_operation, parent, name) = self.open_parent(&path, &cancel).await?;
        if name != OsStr::new("auth.json") {
            return Err(FileError::invalid("only auth.json takes an account claim"));
        }
        let owner = self.owner()?;
        let nonce = format!(
            "{}\n{}\n{}\n",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| FileError::Io {
                    message: error.to_string(),
                })?
                .as_millis(),
            Uuid::new_v4()
        )
        .into_bytes();
        let marker =
            create_marker(parent.try_clone()?, nonce.clone(), owner, cancel.clone()).await?;
        let id = Uuid::new_v4();
        let claim = Arc::new(Claim {
            path,
            parent,
            name,
            nonce,
            marker: std::sync::Mutex::new(Some(marker)),
            gate: tokio::sync::Mutex::new(()),
        });
        {
            let mut state = self.state.lock().unwrap();
            self.check(&cancel)?;
            state.claims.insert(id, claim.clone());
        }
        let _ = caller;
        Ok(Claimed { claim_id: id })
    }

    /// Releases this row's claim.
    pub async fn release(&self, request: ReleaseRequest) -> Result<(), FileError> {
        self.release_claim(request.claim_id).await?;
        Ok(())
    }
}

impl FileStorage {
    async fn update_under<F>(
        &self,
        parent: &std::fs::File,
        name: &OsString,
        cancel: &CancellationToken,
        change: &F,
    ) -> Result<Option<()>, FileError>
    where
        F: Fn(Option<Bytes>) -> BoxFuture<'static, Result<Option<Bytes>, FileError>>,
    {
        let owner = self.owner()?;
        let reading = parent.try_clone()?;
        let reading_name = name.clone();
        let reading_cancel = cancel.clone();
        let current = tokio::task::spawn_blocking(move || {
            match super::read(&reading, &reading_name, &owner, &reading_cancel, usize::MAX) {
                Err(FileStorageError::Io(error))
                    if error.kind() == std::io::ErrorKind::NotFound =>
                {
                    Ok(None)
                }
                result => result.map(Some),
            }
        })
        .await??;
        let current = current.map(Bytes::new);
        let next = change(current).await?;
        let Some(next) = next else { return Ok(None) };
        let bytes = next.decode()?;
        if bytes.len() as u64 > WHOLE_LIMIT {
            return Err(FileError::too_large("the new content exceeds 8 MiB"));
        }
        let owner = self.owner()?;
        let parent = parent.try_clone()?;
        let name = name.clone();
        let cancel = cancel.clone();
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            ReplacementMode::Native(Some(std::fs::Permissions::from_mode(0o600)))
        };
        #[cfg(not(unix))]
        let mode = ReplacementMode::Native(None);
        tokio::task::spawn_blocking(move || {
            super::replace_file(
                &parent,
                &name,
                mode,
                &owner,
                &cancel,
                |temp, owner, cancel| {
                    for chunk in bytes.chunks(64 * 1024) {
                        owner.check(cancel)?;
                        temp.write_all(chunk)?;
                    }
                    Ok(())
                },
            )
        })
        .await??;
        Ok(Some(()))
    }
}

async fn create_marker(
    parent: std::fs::File,
    nonce: Vec<u8>,
    owner: Arc<FileStorage>,
    cancel: CancellationToken,
) -> Result<std::fs::File, FileError> {
    loop {
        if cancel.is_cancelled() {
            return Err(FileError::cancelled());
        }
        let parent = parent.try_clone()?;
        let nonce = nonce.clone();
        let owner = owner.clone();
        let cancel = cancel.clone();
        let attempt = tokio::task::spawn_blocking(move || {
            owner.check(&cancel)?;
            match super::native::create_account_file(&parent, OsStr::new("auth.json.lock")) {
                Ok(mut marker) => {
                    marker.write_all(&nonce)?;
                    marker.sync_all()?;
                    Ok::<_, FileStorageError>(Some(marker))
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let _ = super::reclaim_account(&parent)?;
                    Ok(None)
                }
                Err(error) => Err(error.into()),
            }
        })
        .await??;
        if let Some(marker) = attempt {
            return Ok(marker);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

type Source = Arc<tokio::sync::Mutex<Option<std::fs::File>>>;

async fn open_source(path: &str, max_bytes: u64) -> Result<Source, FileError> {
    let path = std::path::PathBuf::from(path);
    let file = tokio::task::spawn_blocking(move || {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Source is not a regular file within the size limit",
            ));
        }
        Ok::<_, std::io::Error>(file)
    })
    .await
    .map_err(|error| FileError::Io {
        message: error.to_string(),
    })?;
    match file {
        Ok(file) => Ok(Arc::new(tokio::sync::Mutex::new(Some(file)))),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
            ) =>
        {
            Err(FileError::invalid(error.to_string()))
        }
        Err(error) => Err(error.into()),
    }
}

async fn next_chunk(source: Source) -> Result<Option<Bytes>, FileError> {
    let mut guard = source.lock().await;
    let Some(file) = guard.as_mut() else {
        return Ok(None);
    };
    let mut buffer = vec![0; PAGE_LIMIT as usize];
    let count = file.read(&mut buffer)?;
    if count == 0 {
        guard.take();
        return Ok(None);
    }
    buffer.truncate(count);
    Ok(Some(Bytes::new(buffer)))
}
