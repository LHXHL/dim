use dim_agent_capabilities::file_storage::{
    FileStorage, FileStoragePlugin,
    plugin_files::{
        ListRequest, MAX_WHOLE_FILE_BYTES, NameRequest, PluginFileError, PluginFiles,
        PluginFilesPlugin, Read, WithLock, WithLockChange, WriteRequestBytes,
    },
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use tokio::sync::oneshot;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/plugin-files-flow")
            .join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self(path.canonicalize().unwrap())
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Capture {
    captured: Arc<OnceLock<(Arc<PluginFiles>, Arc<FileStorage>)>>,
    transactions: Key<PluginFiles>,
    storage: Key<FileStorage>,
}
impl DynPlugin for Capture {
    fn name(&self) -> &str {
        "capture-plugin-files"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.transactions.erase(), self.storage.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let transactions = ctx.require_at(&self.transactions)?;
            let storage = ctx.require_at(&self.storage)?;
            let _ = self.captured.set((transactions, storage));
            Ok(Effect::Done)
        })
    }
}

async fn mount(path: &Path) -> (Arc<PluginFiles>, Arc<FileStorage>) {
    let root = Ctx::root().unwrap();
    (&root.plugin(FileStoragePlugin::new(vec![path.to_path_buf()])))
        .await
        .unwrap();
    let catalog = dim_app_server::catalog();
    let build = rutis_loader::resolve::Build::default();
    let names = Names::copy(&catalog, &build);
    (&root.plugin(PluginFilesPlugin::new(&names, 0).unwrap()))
        .await
        .unwrap();
    let captured = Arc::new(OnceLock::new());
    (&root.plugin(Capture {
        captured: captured.clone(),
        transactions: names.key().unwrap(),
        storage: names.key().unwrap(),
    }))
        .await
        .unwrap();
    captured.get().unwrap().clone()
}

fn text(value: Option<String>) -> Value {
    value.map(Value::String).unwrap_or(Value::Null)
}

fn change(text_value: Option<&str>, value: Value) -> WithLockChange {
    WithLockChange {
        text: text_value.map(str::to_owned),
        value,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_face_serves_text_records_and_raw_bytes() {
    let directory = Directory::new();
    let (files, _storage) = mount(&directory.0).await;
    files
        .create_directory(NameRequest { name: "kit".into() })
        .await
        .unwrap();

    let created = files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "kit/config.json".into(),
            },
            move |current| {
                Box::pin(async move {
                    assert!(current.is_none());
                    Ok(Some(change(
                        Some("first"),
                        json!({"before": text(current)}),
                    )))
                })
            },
        )
        .await
        .unwrap();
    assert_eq!(created, json!({"before": null}));

    let read = files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "kit/config.json".into(),
            },
            |current| Box::pin(async move { Ok(Some(change(None, json!(current)))) }),
        )
        .await
        .unwrap();
    assert_eq!(read, json!("first"));

    let unchanged = files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "kit/config.json".into(),
            },
            |current| Box::pin(async move { Ok(Some(change(None, json!(current)))) }),
        )
        .await
        .unwrap();
    assert_eq!(unchanged, json!("first"));

    let rejected = files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "kit/config.json".into(),
            },
            |_| {
                Box::pin(async {
                    Err(PluginFileError::Rejected {
                        reason: "test".into(),
                        message: "refused".into(),
                    })
                })
            },
        )
        .await;
    assert!(matches!(rejected, Err(PluginFileError::Rejected { .. })));

    let invalid = directory.0.join("kit/invalid.json");
    std::fs::create_dir_all(invalid.parent().unwrap()).unwrap();
    std::fs::write(&invalid, br#"{"version":2,"text":"x"}"#).unwrap();
    let refused = files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "kit/invalid.json".into(),
            },
            |_| Box::pin(async { Ok(Some(change(Some("never"), Value::Null))) }),
        )
        .await;
    assert!(matches!(refused, Err(PluginFileError::InvalidData)));
    assert_eq!(
        std::fs::read(&invalid).unwrap(),
        br#"{"version":2,"text":"x"}"#
    );

    let bytes = vec![7u8; MAX_WHOLE_FILE_BYTES + 1];
    let too_large = files
        .replace_bytes(
            &Ctx::root().unwrap(),
            WriteRequestBytes {
                name: "kit/big.bin".into(),
                bytes: dim_agent_capabilities::file_storage::Bytes::new(&bytes),
            },
        )
        .await;
    assert!(matches!(too_large, Err(PluginFileError::InvalidData)));

    files
        .replace_bytes(
            &Ctx::root().unwrap(),
            WriteRequestBytes {
                name: "kit/raw.bin".into(),
                bytes: dim_agent_capabilities::file_storage::Bytes::new(b"payload"),
            },
        )
        .await
        .unwrap();
    let raw = files
        .read_bytes(NameRequest {
            name: "kit/raw.bin".into(),
        })
        .await
        .unwrap()
        .expect("raw bytes");
    assert_eq!(raw.decode().unwrap(), b"payload");

    let page = files
        .read(Read {
            name: "kit/raw.bin".into(),
            offset: 2,
            length: 3,
        })
        .await
        .unwrap();
    assert_eq!(page.size, 7);
    assert!(!page.eof);
    assert_eq!(page.data.unwrap().decode().unwrap(), b"ylo");

    let last = files
        .read(Read {
            name: "kit/raw.bin".into(),
            offset: 7,
            length: 64 * 1024,
        })
        .await
        .unwrap();
    assert!(last.eof);
    assert!(last.data.unwrap().decode().unwrap().is_empty());

    let missing = files
        .read_bytes(NameRequest {
            name: "kit/absent.bin".into(),
        })
        .await
        .unwrap();
    assert!(missing.is_none());

    let chunks = Arc::new(std::sync::Mutex::new(vec![
        "one".to_owned(),
        "two".to_owned(),
    ]));
    files
        .write(
            &Ctx::root().unwrap(),
            NameRequest {
                name: "kit/streamed.bin".into(),
            },
            move || {
                let next = {
                    let mut chunks = chunks.lock().unwrap();
                    (!chunks.is_empty()).then(|| chunks.remove(0))
                };
                Box::pin(
                    async move { Ok(next.map(dim_agent_capabilities::file_storage::Bytes::new)) },
                )
            },
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(directory.0.join("kit/streamed.bin")).unwrap(),
        b"onetwo"
    );

    let path = files
        .create_directory(NameRequest {
            name: "kit/work/nested".into(),
        })
        .await
        .unwrap();
    assert!(PathBuf::from(&path).is_dir());

    let listing = files
        .list(ListRequest {
            prefix: "kit".into(),
        })
        .await
        .unwrap();
    let names: Vec<_> = listing.iter().map(|entry| entry.name.as_str()).collect();
    assert!(names.contains(&"kit/raw.bin"));
    assert!(names.contains(&"kit/work"));

    files
        .remove(
            &Ctx::root().unwrap(),
            NameRequest {
                name: "kit/work".into(),
            },
        )
        .await
        .unwrap();
    assert!(!directory.0.join("kit/work").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_joins_an_admitted_transaction() {
    let directory = Directory::new();
    let (files, _storage) = mount(&directory.0).await;
    files
        .create_directory(NameRequest { name: "kit".into() })
        .await
        .unwrap();
    let (entered, entered_rx) = oneshot::channel();
    let entered = Arc::new(std::sync::Mutex::new(Some(entered)));
    let (release, released) = oneshot::channel();
    let released = Arc::new(tokio::sync::Mutex::new(Some(released)));
    let transaction = files.clone();
    let task = tokio::spawn(async move {
        transaction
            .with_lock(
                &Ctx::root().unwrap(),
                WithLock {
                    name: "kit/slow.json".into(),
                },
                move |_| {
                    let entered = entered.clone();
                    let released = released.clone();
                    Box::pin(async move {
                        if let Some(entered) = entered.lock().unwrap().take() {
                            let _ = entered.send(());
                        }
                        if let Some(released) = released.lock().await.take() {
                            let _ = released.await;
                        }
                        Ok(Some(change(Some("done"), Value::Null)))
                    })
                },
            )
            .await
    });
    entered_rx.await.unwrap();
    release.send(()).unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(
        std::fs::read(directory.0.join("kit/slow.json")).unwrap(),
        br#"{"version":1,"text":"done"}"#
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn token_transactions_cancel_cleanly_and_do_not_leak_tasks() {
    let directory = Directory::new();
    let root = Ctx::root().unwrap();
    (&root.plugin(FileStoragePlugin::new(vec![directory.0.clone()])))
        .await
        .unwrap();
    let catalog = dim_app_server::catalog();
    let build = rutis_loader::resolve::Build::default();
    let names = Names::copy(&catalog, &build);
    (&root.plugin(PluginFilesPlugin::new(&names, 0).unwrap()))
        .await
        .unwrap();
    let files = root.get::<PluginFiles>().unwrap();
    files
        .create_directory(NameRequest { name: "kit".into() })
        .await
        .unwrap();

    let cancelled = tokio_util::sync::CancellationToken::new();
    cancelled.cancel();
    let refused = PluginFiles::with_lock_with_cancel(
        &files,
        &cancelled,
        WithLock {
            name: "kit/cancelled.json".into(),
        },
        move |_| Box::pin(async move { Ok(Some(change(Some("never"), Value::Null))) }),
    )
    .await;
    assert_eq!(refused, Err(PluginFileError::Cancelled));
    assert!(!directory.0.join("kit/cancelled.json").exists());

    let live = tokio_util::sync::CancellationToken::new();
    let metrics = tokio::runtime::Handle::current().metrics();
    PluginFiles::with_lock_with_cancel(
        &files,
        &live,
        WithLock {
            name: "kit/counter.json".into(),
        },
        move |_| Box::pin(async move { Ok(Some(change(Some("0"), json!(0)))) }),
    )
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let baseline = metrics.num_alive_tasks();

    for round in 1..=50u32 {
        let value = PluginFiles::with_lock_with_cancel(
            &files,
            &live,
            WithLock {
                name: "kit/counter.json".into(),
            },
            move |current| {
                Box::pin(async move {
                    assert!(current.is_some());
                    Ok(Some(change(None, json!(round))))
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(value, json!(round));
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let after = metrics.num_alive_tasks();
    assert!(
        after <= baseline + 2,
        "token-based PluginFiles transactions leaked tasks: baseline={baseline}, after={after}"
    );
    root.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixing_versioned_text_and_raw_bytes_returns_distinct_errors_without_clobbering() {
    let directory = Directory::new();
    let (files, _storage) = mount(&directory.0).await;
    files
        .create_directory(NameRequest { name: "mix".into() })
        .await
        .unwrap();

    let raw_payload = br#"{"count":42}"#;
    let chunks = Arc::new(std::sync::Mutex::new(vec![raw_payload.to_vec()]));
    files
        .write(
            &Ctx::root().unwrap(),
            NameRequest {
                name: "mix/state.json".into(),
            },
            move || {
                let next = chunks.lock().unwrap().pop();
                Box::pin(
                    async move { Ok(next.map(dim_agent_capabilities::file_storage::Bytes::new)) },
                )
            },
        )
        .await
        .unwrap();

    let raw_err = files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "mix/state.json".into(),
            },
            |_| Box::pin(async { Ok(Some(change(Some("never"), Value::Null))) }),
        )
        .await
        .unwrap_err();
    match &raw_err {
        PluginFileError::RawFileNotVersionedText(message) => {
            assert_eq!(
                message,
                "\"mix/state.json\" stores raw bytes written by pluginFiles.write; read with pluginFiles.readBytes or use a separate filename for pluginFiles.withLock"
            );
        }
        other => panic!("expected RawFileNotVersionedText, got {other:?}"),
    }
    let raw_wire = serde_json::to_value(&raw_err).unwrap();
    assert_eq!(raw_wire["code"], "raw_file_not_versioned_text");
    assert_eq!(
        std::fs::read(directory.0.join("mix/state.json")).unwrap(),
        raw_payload
    );

    files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "mix/versioned.json".into(),
            },
            |_| Box::pin(async { Ok(Some(change(Some("versioned payload"), Value::Null))) }),
        )
        .await
        .unwrap();
    let expected_envelope = br#"{"version":1,"text":"versioned payload"}"#;

    let read_bytes_err = files
        .read_bytes(NameRequest {
            name: "mix/versioned.json".into(),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(read_bytes_err, PluginFileError::VersionedTextNotRaw(_)),
        "expected VersionedTextNotRaw from read_bytes, got {read_bytes_err:?}"
    );
    assert_eq!(
        serde_json::to_value(&read_bytes_err).unwrap()["code"],
        "versioned_text_not_raw"
    );

    let read_page_err = files
        .read(Read {
            name: "mix/versioned.json".into(),
            offset: 0,
            length: 64,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(read_page_err, PluginFileError::VersionedTextNotRaw(_)),
        "expected VersionedTextNotRaw from read at offset 0, got {read_page_err:?}"
    );

    let read_offset_err = files
        .read(Read {
            name: "mix/versioned.json".into(),
            offset: 4,
            length: 8,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(read_offset_err, PluginFileError::VersionedTextNotRaw(_)),
        "expected VersionedTextNotRaw from read at non-zero offset, got {read_offset_err:?}"
    );

    let replace_err = files
        .replace_bytes(
            &Ctx::root().unwrap(),
            WriteRequestBytes {
                name: "mix/versioned.json".into(),
                bytes: dim_agent_capabilities::file_storage::Bytes::new(b"overwrite"),
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(replace_err, PluginFileError::VersionedTextNotRaw(_)),
        "expected VersionedTextNotRaw from replace_bytes, got {replace_err:?}"
    );

    let write_err = files
        .write(
            &Ctx::root().unwrap(),
            NameRequest {
                name: "mix/versioned.json".into(),
            },
            || Box::pin(async { Ok(None) }),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(write_err, PluginFileError::VersionedTextNotRaw(_)),
        "expected VersionedTextNotRaw from write, got {write_err:?}"
    );

    assert_eq!(
        std::fs::read(directory.0.join("mix/versioned.json")).unwrap(),
        expected_envelope
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_json_matching_envelope_round_trips_and_legacy_and_lock_guards_hold() {
    let directory = Directory::new();
    let (files, _storage) = mount(&directory.0).await;
    files
        .create_directory(NameRequest { name: "fmt".into() })
        .await
        .unwrap();

    let envelope_like = br#"{"version":1,"text":"hello"}"#;
    files
        .replace_bytes(
            &Ctx::root().unwrap(),
            WriteRequestBytes {
                name: "fmt/raw-json.json".into(),
                bytes: dim_agent_capabilities::file_storage::Bytes::new(envelope_like),
            },
        )
        .await
        .unwrap();

    let read_whole = files
        .read_bytes(NameRequest {
            name: "fmt/raw-json.json".into(),
        })
        .await
        .unwrap()
        .expect("raw json bytes");
    assert_eq!(read_whole.decode().unwrap(), envelope_like);

    let read_page = files
        .read(Read {
            name: "fmt/raw-json.json".into(),
            offset: 0,
            length: 64,
        })
        .await
        .unwrap();
    assert_eq!(read_page.data.unwrap().decode().unwrap(), envelope_like);

    let lock_err = files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "fmt/raw-json.json".into(),
            },
            |_| Box::pin(async { Ok(Some(change(Some("clobber"), Value::Null))) }),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(lock_err, PluginFileError::RawFileNotVersionedText(_)),
        "raw file matching envelope shape must still be rejected by withLock: {lock_err:?}"
    );
    assert_eq!(
        std::fs::read(directory.0.join("fmt/raw-json.json")).unwrap(),
        envelope_like
    );

    let legacy_raw = br#"{"version":1,"text":"legacy"}"#;
    std::fs::write(directory.0.join("fmt/legacy.json"), legacy_raw).unwrap();
    let legacy_read = files
        .read_bytes(NameRequest {
            name: "fmt/legacy.json".into(),
        })
        .await
        .unwrap()
        .expect("unmarked legacy file remains readable as raw");
    assert_eq!(legacy_read.decode().unwrap(), legacy_raw);

    let legacy_overwrite_err = files
        .replace_bytes(
            &Ctx::root().unwrap(),
            WriteRequestBytes {
                name: "fmt/legacy.json".into(),
                bytes: dim_agent_capabilities::file_storage::Bytes::new(b"clobber"),
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            legacy_overwrite_err,
            PluginFileError::VersionedTextNotRaw(_)
        ),
        "ambiguous unmarked legacy record must be protected from raw overwrite: {legacy_overwrite_err:?}"
    );
    assert_eq!(
        std::fs::read(directory.0.join("fmt/legacy.json")).unwrap(),
        legacy_raw
    );

    let upgraded = files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "fmt/legacy.json".into(),
            },
            |current| {
                Box::pin(async move {
                    assert_eq!(current.as_deref(), Some("legacy"));
                    Ok(Some(change(Some("upgraded"), json!(current))))
                })
            },
        )
        .await
        .unwrap();
    assert_eq!(upgraded, json!("legacy"));
    let post_upgrade_err = files
        .read_bytes(NameRequest {
            name: "fmt/legacy.json".into(),
        })
        .await
        .unwrap_err();
    assert!(matches!(
        post_upgrade_err,
        PluginFileError::VersionedTextNotRaw(_)
    ));

    files
        .create_directory(NameRequest {
            name: "fmt-ro".into(),
        })
        .await
        .unwrap();
    let ro_formats = directory.0.join("fmt-ro/.dim-file-storage-formats");
    std::fs::write(&ro_formats, b"blocked").unwrap();
    let failed_raw = files
        .replace_bytes(
            &Ctx::root().unwrap(),
            WriteRequestBytes {
                name: "fmt-ro/env.json".into(),
                bytes: dim_agent_capabilities::file_storage::Bytes::new(envelope_like),
            },
        )
        .await;
    assert!(
        failed_raw.is_err(),
        "raw write must fail when format metadata cannot be persisted"
    );
    assert!(
        !directory.0.join("fmt-ro/env.json").exists(),
        "failed format persistence must not publish raw bytes on disk"
    );
    std::fs::remove_file(&ro_formats).unwrap();
    let seen_by_lock = files
        .with_lock(
            &Ctx::root().unwrap(),
            WithLock {
                name: "fmt-ro/env.json".into(),
            },
            |current| Box::pin(async move { Ok(Some(change(None, json!(current)))) }),
        )
        .await
        .unwrap();
    assert_eq!(seen_by_lock, Value::Null);

    let listing = files
        .list(ListRequest {
            prefix: "fmt".into(),
        })
        .await
        .unwrap();
    assert!(
        listing
            .iter()
            .all(|entry| !entry.name.contains(".dim-file-storage-")),
        "format metadata must stay hidden from list: {listing:?}"
    );

    files
        .remove(
            &Ctx::root().unwrap(),
            NameRequest {
                name: "fmt/legacy.json".into(),
            },
        )
        .await
        .unwrap();
    files
        .replace_bytes(
            &Ctx::root().unwrap(),
            WriteRequestBytes {
                name: "fmt/legacy.json".into(),
                bytes: dim_agent_capabilities::file_storage::Bytes::new(b"reused-raw"),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        files
            .read_bytes(NameRequest {
                name: "fmt/legacy.json".into(),
            })
            .await
            .unwrap()
            .unwrap()
            .decode()
            .unwrap(),
        b"reused-raw"
    );

    let (entered, entered_rx) = oneshot::channel();
    let entered = Arc::new(std::sync::Mutex::new(Some(entered)));
    let (release, released) = oneshot::channel();
    let released = Arc::new(tokio::sync::Mutex::new(Some(released)));
    let locker = files.clone();
    let lock_task = tokio::spawn(async move {
        locker
            .with_lock(
                &Ctx::root().unwrap(),
                WithLock {
                    name: "fmt/raced.json".into(),
                },
                move |_| {
                    let entered = entered.clone();
                    let released = released.clone();
                    Box::pin(async move {
                        if let Some(entered) = entered.lock().unwrap().take() {
                            let _ = entered.send(());
                        }
                        if let Some(released) = released.lock().await.take() {
                            let _ = released.await;
                        }
                        Ok(Some(change(Some("locked-vtext"), Value::Null)))
                    })
                },
            )
            .await
    });
    entered_rx.await.unwrap();

    let writer = files.clone();
    let raw_task = tokio::spawn(async move {
        writer
            .replace_bytes(
                &Ctx::root().unwrap(),
                WriteRequestBytes {
                    name: "fmt/raced.json".into(),
                    bytes: dim_agent_capabilities::file_storage::Bytes::new(b"race-raw"),
                },
            )
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    assert!(
        !raw_task.is_finished(),
        "replace_bytes must wait on the per-file write lock"
    );
    release.send(()).unwrap();
    lock_task.await.unwrap().unwrap();
    let raced_err = raw_task.await.unwrap().unwrap_err();
    assert!(
        matches!(raced_err, PluginFileError::VersionedTextNotRaw(_)),
        "replace_bytes must check destination format under the write lock: {raced_err:?}"
    );
    assert_eq!(
        std::fs::read(directory.0.join("fmt/raced.json")).unwrap(),
        br#"{"version":1,"text":"locked-vtext"}"#
    );

    files
        .remove(&Ctx::root().unwrap(), NameRequest { name: "fmt".into() })
        .await
        .unwrap();
    assert!(!directory.0.join("fmt").exists());
}
