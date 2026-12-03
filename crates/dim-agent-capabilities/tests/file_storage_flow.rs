use dim_agent_capabilities::file_storage::{
    AddRoot, Bytes, ClaimRequest, EntryKind, FileError, FileStorage, FileStoragePlugin,
    ImportRequest, Name, PathRequest, Permissions, ReadRequest, ReleaseRequest, RemoveTarget,
    RootRef, StatKind, UpdateRequest, WriteRequest,
};
use rutis::host::{BoxFuture, CtxHost, FiberState, FiberView};
use rutis::{Ctx, Plugin};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use tokio_util::sync::CancellationToken;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let directory = std::env::temp_dir()
            .join("dim-file-storage-flow")
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(directory.join("authorized")).unwrap();
        Self(directory.canonicalize().unwrap())
    }
    fn root(&self) -> PathBuf {
        self.0.join("authorized")
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Consumer {
    captured: Arc<OnceLock<Arc<FileStorage>>>,
}
impl Plugin for Consumer {
    type Deps = (Arc<FileStorage>,);
    fn name(&self) -> &str {
        "test.file-storage-consumer"
    }
    async fn apply(&self, _: &Ctx, (storage,): Self::Deps) -> rutis::Result {
        assert!(self.captured.set(storage).is_ok());
        Ok(())
    }
}

async fn mount(path: PathBuf) -> (Ctx, FiberView, Arc<FileStorage>) {
    let root = Ctx::root().unwrap();
    let plugin = root.plugin(FileStoragePlugin::new(vec![path]));
    let captured = Arc::new(OnceLock::new());
    let consumer = root.plugin(Consumer {
        captured: captured.clone(),
    });
    let mut status = consumer.watch();
    while status.borrow().state != FiberState::Active {
        assert_ne!(
            status.borrow().state,
            FiberState::Failed,
            "{:?}",
            *status.borrow()
        );
        status.changed().await.unwrap();
    }
    let storage = captured.get().unwrap().clone();
    (root, plugin, storage)
}

fn source(
    chunks: Vec<Option<&'static [u8]>>,
) -> impl Fn() -> BoxFuture<'static, Result<Option<Bytes>, FileError>> {
    let chunks = std::sync::Arc::new(std::sync::Mutex::new(chunks.into_iter()));
    move || {
        let chunk = chunks.lock().unwrap().next().flatten();
        Box::pin(async move { Ok(chunk.map(Bytes::new)) })
    }
}

fn whole(
    bytes: &[u8],
) -> impl Fn(Option<Bytes>) -> BoxFuture<'static, Result<Option<Bytes>, FileError>> {
    let bytes = bytes.to_vec();
    move |_| {
        let bytes = bytes.clone();
        Box::pin(async move { Ok(Some(Bytes::new(bytes))) })
    }
}

fn rejected() -> impl Fn(Option<Bytes>) -> BoxFuture<'static, Result<Option<Bytes>, FileError>> {
    move |_| Box::pin(async { Err(FileError::rejected("conflict", "revision moved")) })
}

async fn root_of(storage: &FileStorage, root: &Path) -> (usize, PathBuf) {
    let added = storage
        .add_root(AddRoot {
            path: root.to_string_lossy().into_owned(),
        })
        .await
        .unwrap();
    let path = storage
        .root_path(RootRef { root: added.root })
        .await
        .unwrap()
        .path;
    (added.root, PathBuf::from(path))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[tokio::test]
async fn the_face_reads_writes_updates_lists_and_removes() {
    let directory = Directory::new();
    let root = directory.root();
    let (_ctx, _plugin, storage) = mount(root.clone()).await;
    let (_index, path) = root_of(&storage, &root).await;
    assert_eq!(path, root);

    let document = path.join("document.json");
    let written = storage
        .write(
            WriteRequest {
                path: text(&document),
                permissions: Permissions::Preserve,
            },
            source(vec![Some(b"{\"a\":"), Some(b"1}")]),
        )
        .await
        .unwrap();
    assert_eq!(written.size, 7);

    let whole_document = storage
        .read(ReadRequest {
            path: text(&document),
            offset: None,
            length: None,
        })
        .await
        .unwrap();
    assert_eq!(whole_document.size, 7);
    assert!(whole_document.eof);
    assert_eq!(whole_document.data.unwrap().decode().unwrap(), b"{\"a\":1}");

    let stat = storage
        .stat(PathRequest {
            path: text(&document),
        })
        .await
        .unwrap();
    assert_eq!(stat.kind, StatKind::File);
    assert_eq!(stat.size, 7);

    let page = storage
        .read(ReadRequest {
            path: text(&document),
            offset: Some(5),
            length: Some(2),
        })
        .await
        .unwrap();
    assert_eq!(page.data.unwrap().decode().unwrap(), b"1}".to_vec());
    assert!(page.eof);
    let empty = storage
        .read(ReadRequest {
            path: text(&document),
            offset: Some(7),
            length: Some(2),
        })
        .await
        .unwrap();
    assert!(empty.eof);
    assert!(empty.data.unwrap().decode().unwrap().is_empty());
    assert!(matches!(
        storage
            .read(ReadRequest {
                path: text(&document),
                offset: Some(8),
                length: Some(1),
            })
            .await,
        Err(FileError::Invalid { .. })
    ));

    let missing = storage
        .read(ReadRequest {
            path: text(&path.join("nothing.json")),
            offset: None,
            length: None,
        })
        .await
        .unwrap();
    assert!(missing.data.is_none());

    let updated = storage
        .update(
            UpdateRequest {
                path: text(&document),
                claim_id: None,
            },
            whole(b"{\"a\":2}"),
        )
        .await
        .unwrap();
    assert!(updated.applied);
    let unchanged = storage
        .update(
            UpdateRequest {
                path: text(&document),
                claim_id: None,
            },
            rejected(),
        )
        .await;
    assert!(matches!(unchanged, Err(FileError::Rejected { .. })));
    assert_eq!(
        storage
            .read(ReadRequest {
                path: text(&document),
                offset: None,
                length: None,
            })
            .await
            .unwrap()
            .data
            .unwrap()
            .decode()
            .unwrap(),
        b"{\"a\":2}"
    );
    let skipped = storage
        .update(
            UpdateRequest {
                path: text(&path.join("new.json")),
                claim_id: None,
            },
            |_| Box::pin(async { Ok(None) }),
        )
        .await
        .unwrap();
    assert!(!skipped.applied);
    assert!(!path.join("new.json").exists(), "None creates nothing");

    let directory_path = path.join("a/b/c");
    storage
        .create_directory(PathRequest {
            path: text(&directory_path),
        })
        .await
        .unwrap();
    assert!(directory_path.is_dir());
    assert_eq!(
        storage
            .stat(PathRequest {
                path: text(&directory_path)
            })
            .await
            .unwrap()
            .kind,
        StatKind::Directory
    );

    storage
        .write(
            WriteRequest {
                path: text(&path.join("a/b/c/entry.bin")),
                permissions: Permissions::Preserve,
            },
            source(vec![Some(b"x")]),
        )
        .await
        .unwrap();
    let listing = storage
        .list(PathRequest {
            path: text(&path.join("a/b/c")),
        })
        .await
        .unwrap();
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].name, Name::new("entry.bin"));
    assert_eq!(listing.entries[0].kind, EntryKind::File);

    storage
        .remove(RemoveTarget::Entry {
            parent: text(&path.join("a/b/c")),
            name: Name::new("entry.bin"),
        })
        .await
        .unwrap();
    assert!(!path.join("a/b/c/entry.bin").exists());
    storage
        .remove(RemoveTarget::Path {
            path: text(&path.join("a")),
        })
        .await
        .unwrap();
    assert!(!path.join("a").exists());

    let missing_source = storage
        .import(ImportRequest {
            path: text(&path.join("imported.bin")),
            source: "/definitely/not/here".into(),
            max_bytes: 1024,
            permissions: Permissions::Preserve,
        })
        .await;
    assert!(matches!(missing_source, Err(FileError::Invalid { .. })));

    let host_source = directory.0.join("source.bin");
    fs::write(&host_source, b"host bytes").unwrap();
    let imported = storage
        .import(ImportRequest {
            path: text(&path.join("imported.bin")),
            source: text(&host_source),
            max_bytes: 1024,
            permissions: Permissions::Preserve,
        })
        .await
        .unwrap();
    assert_eq!(imported.size, 10);
    assert_eq!(fs::read(path.join("imported.bin")).unwrap(), b"host bytes");
}

#[tokio::test]
async fn a_claim_holds_the_marker_across_updates() {
    let directory = Directory::new();
    let root = directory.root();
    let (_ctx, _plugin, storage) = mount(root.clone()).await;
    let (_index, path) = root_of(&storage, &root).await;
    let auth = path.join("auth.json");

    let caller = Ctx::root().unwrap();
    let claimed = storage
        .claim(&caller, ClaimRequest { path: text(&auth) })
        .await
        .unwrap();
    assert!(path.join("auth.json.lock").exists());

    storage
        .update(
            UpdateRequest {
                path: text(&auth),
                claim_id: Some(claimed.claim_id),
            },
            whole(b"{\"token\":\"one\"}"),
        )
        .await
        .unwrap();
    assert_eq!(fs::read(&auth).unwrap(), b"{\"token\":\"one\"}".to_vec());

    let blocked = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        storage.write(
            WriteRequest {
                path: text(&auth),
                permissions: Permissions::Preserve,
            },
            source(vec![Some(b"x")]),
        ),
    )
    .await;
    assert!(blocked.is_err(), "write waits for the held marker");

    storage
        .release(ReleaseRequest {
            claim_id: claimed.claim_id,
        })
        .await
        .unwrap();
    assert!(!path.join("auth.json.lock").exists());
    assert_eq!(fs::read(&auth).unwrap(), b"{\"token\":\"one\"}".to_vec());

    let _ = CancellationToken::new();
}
