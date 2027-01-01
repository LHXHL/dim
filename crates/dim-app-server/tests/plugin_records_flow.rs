use dim_agent_capabilities::{
    defaults,
    file_storage::plugin_records::{
        CommitRecords, PAGE_BYTES, PluginRecords, ReadRecords, RecordChange, RecordError,
        RecordsCommitted, Revision,
    },
};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_app_server::{RunningServer, ServerConfig, serve};
use rutis::host::CtxHost;
use rutis_bridge::session::{HostDispatch, host_key, settle};
use serde_json::{Value, json};
use std::path::Path;

async fn start(home: &Path, shared: bool) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_hosts(&mut builder);
    serve(
        builder,
        ServerConfig {
            database_path: Some(home.join("dimcode.sqlite")),
            session_postgres_url_file: shared.then(|| {
                std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
                    .unwrap()
                    .into()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn dispatch(
    server: &RunningServer,
    method: &str,
    request: Value,
) -> Result<Value, rutis_bridge::session::Error> {
    let face = server
        .root()
        .get_at::<dyn HostDispatch>(&host_key("pluginRecords"))
        .unwrap();
    let reply = face.invoke(method, json!([request]).into())?;
    Ok(settle(reply).await?.json().unwrap())
}

async fn records(shared: bool) {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path(), shared).await;
    let native = server.service::<PluginRecords>().unwrap();
    let store = uuid::Uuid::new_v4().to_string();
    let mut read = ReadRecords {
        store: store.clone(),
        after: None,
        at: None,
        limit: 0,
    };
    let empty = native.read(read.clone()).await.unwrap();
    assert_eq!(empty.revision, Revision(0));
    assert!(empty.records.is_empty());
    assert_eq!(empty.shared, shared);
    let invalid = ReadRecords {
        limit: 257,
        ..read.clone()
    };
    assert_eq!(
        native.read(invalid.clone()).await,
        Err(RecordError::Invalid)
    );
    assert_eq!(
        dispatch(&server, "read", json!(invalid))
            .await
            .unwrap_err()
            .code(),
        Some("invalid")
    );
    let aborted = json!({"store":store, "base":"0", "changes":[
        {"op":"insert","key":"partial","body":"must roll back"},
        {"op":"delete","key":"missing"}
    ]});
    assert_eq!(
        dispatch(&server, "commit", aborted)
            .await
            .unwrap_err()
            .code(),
        Some("conflict")
    );
    assert_eq!(native.read(read.clone()).await.unwrap(), empty);
    let write = json!({"store": store,"base":"0","changes":[
        {"op":"insert","key":"é","body":"third"},
        {"op":"insert","key":"a","body":"second"},
        {"op":"insert","key":"Z","body":"first"}
    ]});
    assert_eq!(
        dispatch(&server, "commit", write.clone()).await.unwrap(),
        json!({"revision":"1"})
    );
    let stale = native
        .commit(serde_json::from_value(write.clone()).unwrap())
        .await;
    assert_eq!(stale, Err(RecordError::Conflict));
    assert_eq!(
        dispatch(&server, "commit", write).await.unwrap_err().code(),
        Some("conflict")
    );
    read.limit = 2;
    let first = native.read(read.clone()).await.unwrap();
    assert_eq!(first.next.as_deref(), Some("a"));
    assert_eq!(first.records[0].key, "Z");
    assert_eq!(first.records[1].body, "second");
    assert_eq!(
        dispatch(&server, "read", json!(read)).await.unwrap(),
        json!(first)
    );
    read.at = Some(first.revision);
    read.after = first.next.clone();
    let tail = native.read(read.clone()).await.unwrap();
    assert_eq!(tail.records.len(), 1);
    assert_eq!(tail.records[0].key, "é");
    assert!(tail.next.is_none());

    for (changes, error, code) in [
        (
            json!([{"op":"delete","key":"Z"},{"op":"insert","key":"a","body":"duplicate"}]),
            RecordError::Conflict,
            "conflict",
        ),
        (
            json!([{"op":"insert","key":"A","body":"transient"},{"op":"replace","key":"unknown","body":"absent"}]),
            RecordError::Conflict,
            "conflict",
        ),
        (
            json!([{"op":"delete","key":""}]),
            RecordError::Invalid,
            "invalid",
        ),
        (
            json!([{"op":"delete","key":"a"},{"op":"delete","key":"a"}]),
            RecordError::Invalid,
            "invalid",
        ),
    ] {
        let request = json!({"store":store, "base":"1", "changes":changes});
        assert_eq!(
            native
                .commit(serde_json::from_value(request.clone()).unwrap())
                .await,
            Err(error)
        );
        assert_eq!(
            dispatch(&server, "commit", request)
                .await
                .unwrap_err()
                .code(),
            Some(code)
        );
    }
    let mut all = ReadRecords {
        store: store.clone(),
        after: None,
        at: None,
        limit: 2,
    };
    assert_eq!(native.read(all.clone()).await.unwrap(), first);
    let update = CommitRecords {
        store: store.clone(),
        base: Revision(1),
        changes: vec![RecordChange::Replace {
            key: "a".into(),
            body: "x".repeat(PAGE_BYTES + 1),
        }],
    };
    assert_eq!(
        native.commit(update).await.unwrap(),
        RecordsCommitted {
            revision: Revision(2)
        }
    );
    assert_eq!(native.read(read.clone()).await, Err(RecordError::Conflict));
    assert_eq!(
        dispatch(&server, "read", json!(read))
            .await
            .unwrap_err()
            .code(),
        Some("conflict")
    );
    all.limit = 256;
    let page = native.read(all.clone()).await.unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].revision, Revision(1));
    assert_eq!(page.next.as_deref(), Some("Z"));
    let page = native
        .read(ReadRecords {
            after: page.next,
            ..all.clone()
        })
        .await
        .unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].revision, Revision(2));
    assert_eq!(page.records[0].body, "x".repeat(PAGE_BYTES + 1));
    assert_eq!(page.next.as_deref(), Some("a"));
    let last = native
        .read(ReadRecords {
            after: page.next,
            ..all.clone()
        })
        .await
        .unwrap();
    assert_eq!(last.records.len(), 1);
    assert_eq!(last.records[0].key, "é");
    assert_eq!(last.next, None);
    let delete = CommitRecords {
        store,
        base: Revision(2),
        changes: ["Z", "a", "é"]
            .into_iter()
            .map(|key| RecordChange::Delete { key: key.into() })
            .collect(),
    };
    native.commit(delete).await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(native.read(all.clone()).await, Err(RecordError::Closed));
    drop(native);

    let reopened = start(dir.path(), shared).await;
    let persisted = dispatch(&reopened, "read", json!(all)).await.unwrap();
    assert_eq!(
        persisted,
        json!({"records":[],"shared":shared,"revision":"3"})
    );
    reopened.shutdown();
    reopened.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_records_match_the_wire_and_keep_the_head_after_deletion() {
    records(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable PostgreSQL database via DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_records_match_the_wire_and_keep_the_head_after_deletion() {
    records(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database via DIM_TEST_POSTGRES_URL_FILE"]
async fn overlapping_postgres_writers_cannot_both_commit_the_same_revision() {
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    let a = start(left.path(), true).await;
    let b = start(right.path(), true).await;
    let store = uuid::Uuid::new_v4().to_string();
    for base in 0..=1 {
        let write = |key: &str| {
            json!({"store":store,"base":base.to_string(),"changes":[
                {"op":"insert","key":format!("{base}/{key}"),"body":key}
            ]})
        };
        let (first, second) = tokio::join!(
            dispatch(&a, "commit", write("a")),
            dispatch(&b, "commit", write("b"))
        );
        let (Ok(winner), Err(loser)) = (match (first, second) {
            (Err(error), ok) => (ok, Err(error)),
            other => other,
        }) else {
            panic!("exactly one writer commits")
        };
        assert_eq!(winner["revision"], (base + 1).to_string());
        assert_eq!(loser.code(), Some("conflict"));
    }
    let page = dispatch(&a, "read", json!({"store":store,"limit":256}))
        .await
        .unwrap();
    assert_eq!(page["records"].as_array().unwrap().len(), 2);
    a.shutdown();
    b.shutdown();
    a.join().await.unwrap();
    b.join().await.unwrap();
}
