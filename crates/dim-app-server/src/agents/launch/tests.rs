use super::*;
use crate::agents::{AgentIndex, CreateSessionError, LaunchRequest};
use crate::protocol::{Create, PROTOCOL_VERSION, SessionOrigin};
use crate::storage::LaunchKeyInput;
use dim_agent_capabilities::methods::RpcError;
use dim_agent_runtime::{AgentError, SessionConfig};
use rusqlite::Connection;
use serde_json::json;
use std::{collections::HashMap, path::Path, time::Duration};

async fn serve(directory: &Path) -> crate::RunningServer {
    crate::serve(
        crate::agents::tests::builder(),
        crate::ServerConfig {
            database_path: Some(directory.join("dimcode.sqlite")),
            startup_timeout: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn create_request(cwd: &str, headers: &[(&str, &str)]) -> Create {
    let headers: HashMap<String, String> = headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    serde_json::from_value(json!({
        "cwd": cwd,
        "launchId": "launch-key",
        "startup": {
            "connection": {
                "apiFormat": "openai-chat",
                "baseUrl": "https://model.example/v1",
                "apiKey": "secret-key",
                "authToken": "secret-token",
                "headers": headers,
            }
        }
    }))
    .unwrap()
}

#[test]
fn create_fingerprints_are_canonical_and_hash_connection_secrets() {
    let one = create_request("/workspace/one", &[("X-B", "second"), ("X-A", "first")]);
    let two = create_request("/workspace/one", &[("X-A", "first"), ("X-B", "second")]);
    let first = crate::connection::create_launch_fingerprint(&one, PROTOCOL_VERSION).unwrap();
    let second = crate::connection::create_launch_fingerprint(&two, PROTOCOL_VERSION).unwrap();
    assert_eq!(first, second);
    assert!(first.contains("\"entry\":\"session.create\""), "{first}");
    for secret in ["secret-key", "secret-token", "second", "first"] {
        assert!(!first.contains(secret), "{secret} leaked into {first}");
    }
    assert!(!first.contains("\"skills\""), "{first}");
    let mut selected = create_request("/workspace/one", &[("X-B", "second"), ("X-A", "first")]);
    selected.skills = Some(vec!["docs-style".into()]);
    let with_skills =
        crate::connection::create_launch_fingerprint(&selected, PROTOCOL_VERSION).unwrap();
    assert_ne!(with_skills, first);
    assert!(
        with_skills.contains("\"skills\":[\"docs-style\"]"),
        "{with_skills}"
    );
    let mut changed = one;
    changed.cwd = "/workspace/two".into();
    assert_ne!(
        crate::connection::create_launch_fingerprint(&changed, PROTOCOL_VERSION).unwrap(),
        first
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_store_keeps_only_digested_connection_secrets() {
    let directory = tempfile::tempdir().unwrap();
    let server = serve(directory.path()).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let request = create_request(&directory.path().to_string_lossy(), &[("X-A", "first")]);
    let fingerprint =
        crate::connection::create_launch_fingerprint(&request, PROTOCOL_VERSION).unwrap();
    let key = format!("digest:{}", uuid::Uuid::new_v4());
    index
        .reserve_launch_key(key.clone(), fingerprint, 0)
        .await
        .unwrap();
    let connection = Connection::open(directory.path().join("dimcode.sqlite")).unwrap();
    let stored: String = connection
        .query_row(
            "SELECT fingerprint FROM session_launch_keys WHERE launch_id=?1",
            [key.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(stored.contains("\"entry\":\"session.create\""), "{stored}");
    for secret in ["secret-key", "secret-token"] {
        assert!(!stored.contains(secret), "{secret} leaked into {stored}");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plugin_launch_key_conflicts_with_a_create_fingerprint() {
    let directory = tempfile::tempdir().unwrap();
    let server = serve(directory.path()).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let cwd = directory.path().to_string_lossy().into_owned();
    let key = format!("plugin:{}", uuid::Uuid::new_v4());
    index
        .launch(LaunchRequest {
            launch_id: Some(key.clone()),
            agent: None,
            cwd: cwd.clone(),
            model: None,
            reasoning_effort: None,
            policy: None,
            starter: None,
            origin: None,
            title: None,
            tools: None,
            skills: None,
            worktree: None,
        })
        .await
        .unwrap();
    let request = create_request(&cwd, &[("X-A", "first")]);
    let fingerprint =
        crate::connection::create_launch_fingerprint(&request, PROTOCOL_VERSION).unwrap();
    assert!(matches!(
        index.begin_launch(&key, &fingerprint).await.unwrap(),
        LaunchStart::Conflict
    ));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_reservation_is_reclaimed_and_the_flight_stays_exclusive() {
    let directory = tempfile::tempdir().unwrap();
    let server = serve(directory.path()).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let request = create_request(&directory.path().to_string_lossy(), &[("X-A", "first")]);
    let fingerprint =
        crate::connection::create_launch_fingerprint(&request, PROTOCOL_VERSION).unwrap();
    let key = format!("stale:{}", uuid::Uuid::new_v4());
    index
        .reserve_launch_key(key.clone(), fingerprint.clone(), 0)
        .await
        .unwrap();
    let mut claim = match index.begin_launch(&key, &fingerprint).await.unwrap() {
        LaunchStart::Claimed(claim) => claim,
        _ => panic!("a stale reservation is reclaimed"),
    };
    assert!(index.reserve_launch(&mut claim).await.unwrap().is_none());
    assert!(matches!(
        index.begin_launch(&key, &fingerprint).await,
        Err(AgentError::Reloading(_))
    ));
    let record = index.launch_key(key.clone()).await.unwrap().unwrap();
    assert!(record.session_id.is_none());
    assert!(!record.published);
    let host = index.host(None).unwrap();
    let input = claim.input("{}".into(), None);
    let (session, _, _) = index
        .create_with_worktree(
            &host,
            SessionConfig {
                cwd: directory.path().to_string_lossy().into_owned(),
                ..Default::default()
            },
            PROTOCOL_VERSION,
            SessionOrigin::Client,
            None,
            Some(input),
            Default::default(),
            |_| Box::pin(async { Ok(()) }),
        )
        .await
        .unwrap_or_else(|_| panic!("the reserved creation starts"));
    index
        .set_launch_published(key, session.id().to_owned())
        .await
        .unwrap();
    assert!(index.session_exists(session.id()).await.unwrap());
    drop(host);
    drop(claim);
    drop(index);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_finish_rolls_back_the_session_and_releases_the_key() {
    let directory = tempfile::tempdir().unwrap();
    let server = serve(directory.path()).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let host = index.host(None).unwrap();
    let cwd = directory.path().to_string_lossy().into_owned();
    let request = create_request(&cwd, &[("X-A", "first")]);
    let fingerprint =
        crate::connection::create_launch_fingerprint(&request, PROTOCOL_VERSION).unwrap();
    let key = format!("finish:{}", uuid::Uuid::new_v4());
    let mut claim = match index.begin_launch(&key, &fingerprint).await.unwrap() {
        LaunchStart::Claimed(claim) => claim,
        _ => panic!("a new key starts a claim"),
    };
    assert!(index.reserve_launch(&mut claim).await.unwrap().is_none());
    let input = claim.input("{}".into(), None);
    let config = SessionConfig {
        cwd: cwd.clone(),
        ..Default::default()
    };
    let failed = index
        .start_with_worktree(
            &host,
            config.clone(),
            PROTOCOL_VERSION,
            SessionOrigin::Client,
            None,
            Some(input),
            Default::default(),
            |_| {
                Box::pin(async {
                    Err(CreateSessionError::Rpc(RpcError::app(
                        -32000,
                        "fixture_failure",
                        "finish failed",
                    )))
                })
            },
        )
        .await;
    assert!(failed.is_err());
    assert!(index.launch_key(key.clone()).await.unwrap().is_none());
    let connection = Connection::open(directory.path().join("dimcode.sqlite")).unwrap();
    let sessions: i64 = connection
        .query_row("SELECT count(*) FROM agent_sessions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(sessions, 0, "a failed finish leaves no Session row");
    drop(claim);
    let mut claim = match index.begin_launch(&key, &fingerprint).await.unwrap() {
        LaunchStart::Claimed(claim) => claim,
        _ => panic!("the released key can start again"),
    };
    assert!(index.reserve_launch(&mut claim).await.unwrap().is_none());
    let input = claim.input("{}".into(), None);
    let (session, _, _) = index
        .create_with_worktree(
            &host,
            config,
            PROTOCOL_VERSION,
            SessionOrigin::Client,
            None,
            Some(input),
            Default::default(),
            |_| Box::pin(async { Ok(()) }),
        )
        .await
        .unwrap_or_else(|_| panic!("the reserved creation starts"));
    index
        .set_launch_published(key.clone(), session.id().to_owned())
        .await
        .unwrap();
    assert!(index.session_exists(session.id()).await.unwrap());
    drop(claim);
    drop(host);
    drop(index);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn discarding_a_pending_creation_rolls_back_its_session_and_key() {
    let directory = tempfile::tempdir().unwrap();
    let server = serve(directory.path()).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let host = index.host(None).unwrap();
    let cwd = directory.path().to_string_lossy().into_owned();
    let request = create_request(&cwd, &[("X-A", "first")]);
    let fingerprint =
        crate::connection::create_launch_fingerprint(&request, PROTOCOL_VERSION).unwrap();
    let key = format!("discard:{}", uuid::Uuid::new_v4());
    let mut claim = match index.begin_launch(&key, &fingerprint).await.unwrap() {
        LaunchStart::Claimed(claim) => claim,
        _ => panic!("a new key starts a claim"),
    };
    assert!(index.reserve_launch(&mut claim).await.unwrap().is_none());
    let input: LaunchKeyInput = claim.input("{}".into(), None);
    let pending = index
        .start_with_worktree(
            &host,
            SessionConfig {
                cwd,
                ..Default::default()
            },
            PROTOCOL_VERSION,
            SessionOrigin::Client,
            None,
            Some(input),
            Default::default(),
            |_| Box::pin(async { Ok(()) }),
        )
        .await
        .unwrap_or_else(|_| panic!("the reserved creation starts"));
    let session = pending.session().id().to_owned();
    pending.discard().await;
    assert!(index.launch_key(key).await.unwrap().is_none());
    assert!(!index.session_exists(&session).await.unwrap());
    drop(claim);
    drop(host);
    drop(index);
    server.shutdown();
    server.join().await.unwrap();
}
