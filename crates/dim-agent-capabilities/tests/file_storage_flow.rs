use dim_agent_capabilities::file_storage::{
    AddRoot, Bytes, EntryKind, FileError, FileStorage, FileStoragePlugin, FileStorageRoots,
    ImportRequest, Name, PathRequest, Permissions, ReadRequest, RemoveTarget, RootRef, StatKind,
    UpdateRequest, WriteRequest,
};
use rutis::host::{BoxFuture, CtxHost, FiberState, FiberView};
use rutis::{Ctx, Plugin};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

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

async fn mount(path: PathBuf) -> (Ctx, FiberView, Arc<FileStorage>, Arc<FileStorageRoots>) {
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
    let roots = root.get::<FileStorageRoots>().unwrap();
    (root, plugin, storage, roots)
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

async fn root_of(storage: &FileStorage, roots: &FileStorageRoots, root: &Path) -> (usize, PathBuf) {
    let added = roots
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
    run_the_face_reads_writes_updates_lists_and_removes().await;
}

async fn run_the_face_reads_writes_updates_lists_and_removes() {
    let directory = Directory::new();
    let root = directory.root();
    let (ctx, _plugin, storage, roots) = mount(root.clone()).await;
    let (_index, path) = root_of(&storage, &roots, &root).await;
    assert_eq!(path, root);

    let document = path.join("document.json");
    let written = storage
        .write(
            &ctx,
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
            &ctx,
            UpdateRequest {
                path: text(&document),
            },
            whole(b"{\"a\":2}"),
        )
        .await
        .unwrap();
    assert!(updated.applied);
    let unchanged = storage
        .update(
            &ctx,
            UpdateRequest {
                path: text(&document),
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
            &ctx,
            UpdateRequest {
                path: text(&path.join("new.json")),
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
            &ctx,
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
        .remove(
            &ctx,
            RemoveTarget::Entry {
                parent: text(&path.join("a/b/c")),
                name: Name::new("entry.bin"),
            },
        )
        .await
        .unwrap();
    assert!(!path.join("a/b/c/entry.bin").exists());
    storage
        .remove(
            &ctx,
            RemoveTarget::Path {
                path: text(&path.join("a")),
            },
        )
        .await
        .unwrap();
    assert!(!path.join("a").exists());

    let missing_source = storage
        .import(
            &ctx,
            ImportRequest {
                path: text(&path.join("imported.bin")),
                source: "/definitely/not/here".into(),
                max_bytes: 1024,
                permissions: Permissions::Preserve,
            },
        )
        .await;
    assert!(matches!(missing_source, Err(FileError::Invalid { .. })));

    let host_source = directory.0.join("source.bin");
    fs::write(&host_source, b"host bytes").unwrap();
    let imported = storage
        .import(
            &ctx,
            ImportRequest {
                path: text(&path.join("imported.bin")),
                source: text(&host_source),
                max_bytes: 1024,
                permissions: Permissions::Preserve,
            },
        )
        .await
        .unwrap();
    assert_eq!(imported.size, 10);
    assert_eq!(fs::read(path.join("imported.bin")).unwrap(), b"host bytes");
}

/// Windows CI runs the two face flows under this name.
#[cfg(windows)]
#[test]
fn file_storage_flow() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a test runtime");
    runtime.block_on(async {
        run_the_face_reads_writes_updates_lists_and_removes().await;
    });
}

struct Caller(Arc<OnceLock<Ctx>>);
impl Plugin for Caller {
    type Deps = ();
    fn name(&self) -> &str {
        "test.file-storage-caller"
    }
    async fn apply(&self, ctx: &Ctx, _: Self::Deps) -> rutis::Result {
        let _ = self.0.set(ctx.clone());
        Ok(())
    }
}

#[tokio::test]
async fn a_queued_update_cancelled_with_its_caller_leaves_the_file_unchanged() {
    let directory = Directory::new();
    let root = directory.root();
    let (ctx, _plugin, storage, roots) = mount(root.clone()).await;
    let (_index, path) = root_of(&storage, &roots, &root).await;
    let captured = Arc::new(OnceLock::new());
    let _caller_view = ctx.plugin(Caller(captured.clone()));
    while captured.get().is_none() {
        tokio::task::yield_now().await;
    }
    let caller = captured.get().unwrap().clone();
    let target = path.join("queued.json");

    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let entered = std::sync::Arc::new(std::sync::Mutex::new(Some(entered)));
    let first_caller = caller.clone();
    let first_path = text(&target);
    let writer = storage.clone();
    let first = tokio::spawn(async move {
        writer
            .write(
                &first_caller,
                WriteRequest {
                    path: first_path,
                    permissions: Permissions::Preserve,
                },
                move || {
                    let entered = entered.clone();
                    Box::pin(async move {
                        if let Some(entered) = entered.lock().unwrap().take() {
                            let _ = entered.send(());
                        }
                        std::future::pending().await
                    })
                },
            )
            .await
    });
    entered_rx.await.unwrap();

    let queued = storage.update(
        &caller,
        UpdateRequest {
            path: text(&target),
        },
        whole(b"queued"),
    );
    tokio::pin!(queued);
    tokio::select! {
        result = &mut queued => panic!("the update did not wait: {result:?}"),
        _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
    }
    caller.dispose_self().unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), queued)
        .await
        .unwrap();
    assert!(
        matches!(result, Err(FileError::Cancelled { .. })),
        "{result:?}"
    );
    assert!(!target.exists());
    first.abort();
}

#[tokio::test]
async fn a_source_chunk_above_eight_mebibytes_is_too_large() {
    let directory = Directory::new();
    let root = directory.root();
    let (ctx, _plugin, storage, roots) = mount(root.clone()).await;
    let (_index, path) = root_of(&storage, &roots, &root).await;
    let target = path.join("oversized.bin");
    let chunk = vec![1u8; 8 * 1024 * 1024 + 1];
    let result = storage
        .write(
            &ctx,
            WriteRequest {
                path: text(&target),
                permissions: Permissions::Preserve,
            },
            move || {
                let chunk = chunk.clone();
                Box::pin(async move {
                    Ok(Some(dim_agent_capabilities::file_storage::Bytes::new(
                        chunk,
                    )))
                })
            },
        )
        .await;
    assert!(
        matches!(result, Err(FileError::TooLarge { .. })),
        "{result:?}"
    );
    assert!(!target.exists());
}
