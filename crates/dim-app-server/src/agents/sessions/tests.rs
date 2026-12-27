use super::*;
use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionConfig};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exists_answers_loaded_unloaded_closed_and_deleted() {
    let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/agents-exists")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&directory).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::install(&mut builder);
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(
        &mut builder,
        Arc::new(dim_agent_capabilities::defaults::adapters::MockTools),
    );
    let server = crate::serve(
        builder,
        crate::ServerConfig {
            database_path: Some(directory.join("dimcode.sqlite")),
            startup_timeout: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let agent = server.agent().unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let exists = |id: String| {
        let index = index.clone();
        async move {
            index
                .exists(SessionRequest { session_id: id })
                .await
                .unwrap()
                .exists
        }
    };

    let unloaded = agent
        .create_session(SessionConfig::default(), Default::default())
        .await
        .unwrap();
    let unloaded_id = unloaded.id().to_owned();
    assert!(exists(unloaded_id.clone()).await);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if agent
                .get_session(&unloaded_id)
                .unwrap()
                .unload_if_idle()
                .await
                .unwrap()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        exists(unloaded_id.clone()).await,
        "an unloaded Session exists"
    );
    index.delete(&unloaded_id).await.unwrap();
    assert!(
        !exists(unloaded_id).await,
        "a deleted Session does not exist"
    );

    let closed = agent
        .create_session(SessionConfig::default(), Default::default())
        .await
        .unwrap();
    let closed_id = closed.id().to_owned();
    closed.close().await.unwrap();
    assert!(exists(closed_id.clone()).await, "a closed Session exists");
    index.delete(&closed_id).await.unwrap();
    assert!(!exists(closed_id).await, "a deleted Session does not exist");
    server.shutdown();
    server.join().await.unwrap();
}

#[test]
fn a_routed_call_during_an_index_replacement_is_transient() {
    use serde_json::json;
    let error = super::index_reloading();
    let value = json!(error);
    assert_eq!(value["code"], "session_reloading", "{value}");
    assert!(error.retryable(), "{value}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launch_id_is_idempotent_and_survives_deletion() {
    launch_lifecycle(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database via DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_launch_id_is_idempotent_and_survives_deletion() {
    let file = std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
    launch_lifecycle(Some(file.into())).await;
}

async fn launch_lifecycle(postgres: Option<std::path::PathBuf>) {
    use crate::agents::tests::{builder, call, lookup, stored_input};
    use dim_agent_runtime::{Feature, PartScope};

    let home = tempfile::tempdir().unwrap();
    let directory = home.path();
    let config = |generation: u32| crate::ServerConfig {
        database_path: Some(directory.join(if postgres.is_some() {
            format!("local-{generation}.sqlite")
        } else {
            "dimcode.sqlite".into()
        })),
        session_postgres_url_file: postgres.clone(),
        startup_timeout: Duration::from_secs(30),
        ..Default::default()
    };
    let mut first_builder = builder();
    let failed_session = Arc::new(std::sync::OnceLock::new());
    let reject_first = failed_session.clone();
    first_builder.require_feature(Feature::new("TestLaunchRecovery").when(
        PartScope::Session,
        "TestLaunchRecoverySession",
        move |mount| {
            if reject_first.set(mount.session_id.to_owned()).is_ok() {
                return Err(rutis::host::ErrorKind::PluginFailed(
                    "launch fixture refused publication".into(),
                )
                .into());
            }
            Ok(None)
        },
    ));
    let server = crate::serve(first_builder, config(1)).await.unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let default_agent = index.default_agent_id().to_owned();
    let key = format!("workflow:{}:stage", uuid::Uuid::new_v4());
    let request = || LaunchRequest {
        launch_id: Some(key.clone()),
        agent: None,
        cwd: directory.to_string_lossy().into_owned(),
        model: None,
        reasoning_effort: None,
        policy: None,
        starter: None,
        origin: None,
        title: None,
        tools: None,
        skills: None,
        worktree: None,
    };
    let mut incomplete = request();
    incomplete.title = Some("unpublished".into());
    assert!(
        index
            .reserve_launch_key(key.clone(), launch_fingerprint(&incomplete).unwrap(), 0)
            .await
            .unwrap()
            .is_none()
    );
    let failed = index.launch(incomplete).await.unwrap_err();
    assert!(matches!(failed, SessionsError::Failed { .. }), "{failed:?}");
    assert!(
        !index
            .exists(SessionRequest {
                session_id: failed_session
                    .get()
                    .expect("failed after Session creation")
                    .clone(),
            })
            .await
            .unwrap()
            .exists
    );
    let first = index.launch(request()).await.unwrap();
    let second = index.launch(request()).await.unwrap();
    assert_eq!(first.session_id, second.session_id);
    assert_eq!(first.policy, second.policy);

    let mut changed = request();
    changed.cwd = std::env::temp_dir().to_string_lossy().into_owned();
    assert!(matches!(
        index.launch(changed).await,
        Err(SessionsError::Rejected { .. })
    ));

    let host = index.host(None).unwrap();
    let member_config = SessionConfig {
        cwd: directory.to_string_lossy().into_owned(),
        system_prompt: "test\0prompt".into(),
        collaboration_role: dim_agent_runtime::CollaborationRole::Member,
        ..Default::default()
    };
    let member_state = index.family_state(&first.session_id).await.unwrap();
    let member = index
        .create_session(
            &host,
            member_config,
            PROTOCOL_VERSION,
            Some(crate::agents::MemberEnvironment {
                leader: first.session_id.clone(),
                state: member_state,
            }),
            SessionOrigin::Internal,
            None,
        )
        .await
        .unwrap()
        .id()
        .to_owned();
    drop(host);
    call(&server.root, "call", stored_input(&first.session_id)).await;
    let accepted = call(&server.root, "call", lookup(&first.session_id)).await;
    assert!(
        accepted["value"]["data"]["submission_id"].is_string(),
        "{accepted}"
    );
    drop(index);
    server.shutdown();
    server.join().await.unwrap();

    let server = crate::serve(builder(), config(2)).await.unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    assert_eq!(index.default_agent_id(), default_agent);
    let stored = |id: &str| SessionRequest {
        session_id: id.to_owned(),
    };
    assert!(
        index
            .exists(stored(&first.session_id))
            .await
            .unwrap()
            .exists
    );
    assert!(index.exists(stored(&member)).await.unwrap().exists);
    assert_eq!(
        index.launch(request()).await.unwrap().session_id,
        first.session_id
    );
    assert_eq!(
        call(&server.root, "call", lookup(&first.session_id)).await,
        accepted
    );
    assert!(index.delete(&first.session_id).await.unwrap());
    assert!(
        !index
            .exists(stored(&first.session_id))
            .await
            .unwrap()
            .exists
    );
    assert!(!index.exists(stored(&member)).await.unwrap().exists);
    let after_delete = index.launch(request()).await;
    assert!(
        matches!(after_delete, Err(SessionsError::SessionClosed { .. })),
        "{after_delete:?}"
    );

    drop(index);
    server.shutdown();
    server.join().await.unwrap();
    let server = crate::serve(builder(), config(3)).await.unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let restarted = index.launch(request()).await;
    assert!(
        matches!(restarted, Err(SessionsError::SessionClosed { .. })),
        "{restarted:?}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_without_a_starter_is_read_only_unless_it_requests_a_policy() {
    use crate::agents::sessions::LaunchRequest;
    use dim_agent_types::{PermissionPolicy, PermissionPreset};

    let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/agents-launch-policy")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&directory).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::install(&mut builder);
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(
        &mut builder,
        Arc::new(dim_agent_capabilities::defaults::adapters::MockTools),
    );
    let defaults = SessionConfig {
        permission_policy: PermissionPolicy {
            preset: PermissionPreset::WorkspaceWrite,
            ..PermissionPolicy::default()
        },
        ..SessionConfig::default()
    };
    let server = crate::serve(
        builder,
        crate::ServerConfig {
            database_path: Some(directory.join("dimcode.sqlite")),
            session_defaults: defaults.clone(),
            startup_timeout: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let request = |launch_id: &str, policy: Option<PermissionPolicy>| LaunchRequest {
        launch_id: Some(launch_id.into()),
        agent: None,
        cwd: directory.to_string_lossy().into_owned(),
        model: None,
        reasoning_effort: None,
        policy,
        starter: None,
        origin: None,
        title: None,
        tools: None,
        skills: None,
        worktree: None,
    };

    let launched = index
        .launch(request("workflow:default", None))
        .await
        .unwrap();
    assert_eq!(
        launched.policy,
        PermissionPolicy::default(),
        "a launch that names neither a starter nor a policy is read-only"
    );

    let wider = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    let capped = index
        .launch(request("workflow:capped", Some(wider)))
        .await
        .unwrap();
    assert_eq!(
        capped.policy, defaults.permission_policy,
        "the host Session default still caps a wider request"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launch_id_reclaims_a_stale_reservation() {
    use crate::agents::sessions::{LaunchRequest, launch_fingerprint};

    let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/agents-launch-stale")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&directory).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::install(&mut builder);
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(
        &mut builder,
        Arc::new(dim_agent_capabilities::defaults::adapters::MockTools),
    );
    let server = crate::serve(
        builder,
        crate::ServerConfig {
            database_path: Some(directory.join("dimcode.sqlite")),
            startup_timeout: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let request = LaunchRequest {
        launch_id: Some("workflow:stale:stage".into()),
        agent: None,
        cwd: directory.to_string_lossy().into_owned(),
        model: None,
        reasoning_effort: None,
        policy: None,
        starter: None,
        origin: None,
        title: None,
        tools: None,
        skills: None,
        worktree: None,
    };
    let fingerprint = launch_fingerprint(&request).unwrap();
    let key = request.launch_id.clone().unwrap();
    assert!(
        index
            .reserve_launch_key(key, fingerprint, 0)
            .await
            .unwrap()
            .is_none()
    );
    let launched = index.launch(request).await.unwrap();
    assert!(!launched.session_id.is_empty());
    server.shutdown();
    server.join().await.unwrap();
}

#[test]
fn an_omitted_tool_or_skill_list_keeps_the_stored_fingerprint() {
    use crate::agents::sessions::{LaunchRequest, launch_fingerprint};

    let request = LaunchRequest {
        launch_id: Some("workflow:stage".into()),
        agent: None,
        cwd: "/work".into(),
        model: None,
        reasoning_effort: None,
        policy: None,
        starter: None,
        origin: None,
        title: None,
        tools: None,
        skills: None,
        worktree: None,
    };
    let stored = r#"{"agent":null,"cwd":"/work","model":null,"policy":null,"starter":null,"origin":null,"title":null,"worktree":null}"#;
    assert_eq!(launch_fingerprint(&request).unwrap(), stored);

    let tools = LaunchRequest {
        tools: Some(vec!["exec".into()]),
        ..request.clone()
    };
    let skills = LaunchRequest {
        skills: Some(vec!["review".into()]),
        ..request.clone()
    };
    let effort = LaunchRequest {
        reasoning_effort: Some("high".into()),
        ..request.clone()
    };
    assert_ne!(launch_fingerprint(&effort).unwrap(), stored);
    assert_ne!(launch_fingerprint(&tools).unwrap(), stored);
    assert_ne!(launch_fingerprint(&skills).unwrap(), stored);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_resolution_does_not_consume_the_launch_id() {
    use crate::agents::sessions::LaunchRequest;

    let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/agents-launch-retry")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&directory).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::install(&mut builder);
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(
        &mut builder,
        Arc::new(dim_agent_capabilities::defaults::adapters::MockTools),
    );
    let server = crate::serve(
        builder,
        crate::ServerConfig {
            database_path: Some(directory.join("dimcode.sqlite")),
            startup_timeout: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let request = LaunchRequest {
        launch_id: Some("workflow:retry:stage".into()),
        agent: Some("no-such-agent".into()),
        cwd: directory.to_string_lossy().into_owned(),
        model: None,
        reasoning_effort: None,
        policy: None,
        starter: None,
        origin: None,
        title: None,
        tools: None,
        skills: None,
        worktree: None,
    };
    assert!(index.launch(request).await.is_err());

    let request = LaunchRequest {
        launch_id: Some("workflow:retry:stage".into()),
        agent: None,
        cwd: directory.to_string_lossy().into_owned(),
        model: None,
        reasoning_effort: None,
        policy: None,
        starter: None,
        origin: None,
        title: None,
        tools: None,
        skills: None,
        worktree: None,
    };
    let launched = index.launch(request).await.unwrap();
    assert!(!launched.session_id.is_empty());
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_face_matches_its_typed_rust_binding() {
    use rutis_bridge::session::call_service;
    use serde_json::{Value, json};

    let directory = tempfile::tempdir().unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::install(&mut builder);
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(
        &mut builder,
        Arc::new(dim_agent_capabilities::defaults::adapters::MockTools),
    );
    let server = crate::serve(
        builder,
        crate::ServerConfig {
            database_path: Some(directory.path().join("dimcode.sqlite")),
            startup_timeout: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let sessions = server.root.get::<Sessions>().unwrap();
    let binding_defaults = sessions
        .permission_defaults(dim_agent_capabilities::Empty {})
        .await;
    let wire_defaults: Value =
        call_service(&server.root, "sessions", "permissionDefaults", (json!({}),))
            .await
            .unwrap();
    assert_eq!(
        serde_json::to_value(binding_defaults.unwrap()).unwrap(),
        wire_defaults
    );

    let launched = sessions
        .launch(LaunchRequest {
            launch_id: None,
            agent: None,
            cwd: directory.path().to_string_lossy().into_owned(),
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

    let binding_exists = sessions
        .exists(SessionRequest {
            session_id: launched.session_id.clone(),
        })
        .await;
    let wire_exists: Value = call_service(
        &server.root,
        "sessions",
        "exists",
        (json!({"sessionId": launched.session_id}),),
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(binding_exists.unwrap()).unwrap(),
        wire_exists
    );

    let binding_validate = sessions
        .validate_launch_model(LaunchModelRequest {
            cwd: directory.path().to_string_lossy().into_owned(),
            agent: None,
            model: None,
            reasoning_effort: None,
        })
        .await;
    let wire_validate = call_service::<()>(
        &server.root,
        "sessions",
        "validateLaunchModel",
        (json!({"cwd": directory.path().to_string_lossy()}),),
    )
    .await
    .unwrap_err();
    let binding_validate = binding_validate.unwrap_err();
    assert_eq!(
        serde_json::to_value(&binding_validate).unwrap(),
        wire_validate.data().unwrap()
    );
    assert!(matches!(binding_validate, SessionsError::Rejected { .. }));

    let binding_seq = sessions
        .call(CallRequest::line(
            &launched.session_id,
            "main",
            "timeline",
            "sequence",
            vec![],
        ))
        .await;
    let wire_seq: Value = call_service(
        &server.root,
        "sessions",
        "call",
        (json!({
            "sessionId": launched.session_id,
            "lineId": "main",
            "service": "timeline",
            "method": "sequence",
        }),),
    )
    .await
    .unwrap();
    let binding_seq = binding_seq.unwrap().expect("a routed sequence");
    assert_eq!(binding_seq, wire_seq);
    assert!(binding_seq.is_u64());

    let cancelled = tokio_util::sync::CancellationToken::new();
    cancelled.cancel();
    let refused = sessions
        .call(
            CallRequest::line(
                &launched.session_id,
                "main",
                "timelineContext",
                "input",
                vec![json!({"mode":"append","blocks":[{"type":"raw","text":"late"}]})],
            )
            .with_caller(cancelled),
        )
        .await;
    assert!(
        matches!(refused, Err(SessionsError::SessionReloading { .. })),
        "a cancelled caller row cannot write an input: {refused:?}"
    );

    let missing = sessions
        .call(CallRequest::line(
            "missing",
            "main",
            "timeline",
            "sequence",
            vec![],
        ))
        .await;
    let wire_missing = call_service::<Value>(
        &server.root,
        "sessions",
        "call",
        (json!({
            "sessionId": "missing",
            "lineId": "main",
            "service": "timeline",
            "method": "sequence",
        }),),
    )
    .await
    .unwrap_err();
    let missing = missing.unwrap_err();
    assert_eq!(
        serde_json::to_value(&missing).unwrap(),
        wire_missing.data().unwrap()
    );
    assert!(matches!(missing, SessionsError::NoSession { .. }));

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_prefers_its_request_then_the_profile_selection() {
    use crate::agents::AgentProfile;

    let profile = |name: &str, skills| AgentProfile {
        name: name.into(),
        description: String::new(),
        system_prompt: String::new(),
        tools: None,
        skills,
        model: None,
    };
    for default in [Some(Vec::new()), Some(vec!["host-default".into()])] {
        let home = tempfile::tempdir().unwrap();
        let server = crate::serve(
            crate::agents::tests::builder(),
            crate::ServerConfig {
                database_path: Some(home.path().join("dimcode.sqlite")),
                session_defaults: dim_agent_runtime::SessionConfig {
                    skills: default,
                    ..Default::default()
                },
                startup_timeout: Duration::from_secs(30),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let index = server.root.get::<AgentIndex>().unwrap();
        let docs = index
            .create(
                uuid::Uuid::new_v4(),
                Some(profile("docs", Some(vec!["docs-style".into()]))),
                None,
            )
            .await
            .unwrap()
            .agent_id
            .clone();
        let empty = index
            .create(
                uuid::Uuid::new_v4(),
                Some(profile("empty", Some(Vec::new()))),
                None,
            )
            .await
            .unwrap()
            .agent_id
            .clone();
        let cwd = home.path().to_string_lossy().into_owned();
        let request = |agent: Option<String>, skills: Option<Vec<String>>| LaunchRequest {
            launch_id: None,
            agent,
            cwd: cwd.clone(),
            model: None,
            reasoning_effort: None,
            policy: None,
            starter: None,
            origin: None,
            title: None,
            tools: None,
            skills,
            worktree: None,
        };
        let launched = async |agent: Option<String>, skills: Option<Vec<String>>| {
            let launched = index.launch(request(agent, skills)).await.unwrap();
            index
                .acquire(&launched.session_id)
                .await
                .unwrap()
                .session
                .config()
                .skills
                .clone()
        };
        assert_eq!(
            launched(Some(docs.clone()), Some(vec!["release-ops".into()])).await,
            Some(vec!["release-ops".into()])
        );
        assert_eq!(
            launched(Some(docs.clone()), Some(Vec::new())).await,
            Some(Vec::new())
        );
        assert_eq!(
            launched(Some(docs), None).await,
            Some(vec!["docs-style".into()])
        );
        assert_eq!(launched(Some(empty), None).await, Some(Vec::new()));
        assert_eq!(launched(None, None).await, None);
        server.shutdown();
        server.join().await.unwrap();
    }
}
