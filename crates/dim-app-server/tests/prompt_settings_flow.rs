use dim_agent_capabilities::{
    host::cancelled_on,
    prompt::settings::{PromptSettings, PromptSettingsError},
};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_app_server::{
    ServerConfig, serve,
    settings::{AgentSet, ReadUser, ReplaceUser, Settings, SettingsFaceError, SettingsScope},
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn home() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("dim-prompts-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&path).unwrap();
    path.canonicalize().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_prompts_source_serves_the_three_texts() {
    let home = home();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::mock_hosts(&mut builder);
    dim_agent_capabilities::defaults::install(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("runtime")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let settings = server.service::<Settings>().unwrap();
    let cancel = CancellationToken::new();
    let initial = settings
        .read_user(
            ReadUser {
                source: "prompts".into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    assert_eq!(initial.document, json!({}));
    let updated = settings
        .replace_user(
            ReplaceUser {
                source: "prompts".into(),
                scope: SettingsScope::User,
                expected_revision: initial.revision,
                document: json!({"base": "B", "summary": "S", "skills": "K"}),
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap();
    assert_eq!(updated.document["base"], "B");
    let refused = settings
        .replace_user(
            ReplaceUser {
                source: "prompts".into(),
                scope: SettingsScope::User,
                expected_revision: updated.revision.clone(),
                document: json!({"base": ""}),
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(refused, SettingsFaceError::InvalidDocument { .. }),
        "{refused}"
    );
    for document in [json!({"unknown": "x"}), json!({"base": "   "})] {
        let refused = settings
            .replace_user(
                ReplaceUser {
                    source: "prompts".into(),
                    scope: SettingsScope::User,
                    expected_revision: updated.revision.clone(),
                    document,
                },
                cancelled_on(&cancel),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(refused, SettingsFaceError::InvalidDocument { .. }),
            "{refused}"
        );
    }

    let prompts = server.service::<PromptSettings>().unwrap();
    assert_eq!(
        prompts
            .base(cancelled_on(&cancel))
            .await
            .unwrap()
            .text
            .as_deref(),
        Some("B")
    );
    assert_eq!(
        prompts
            .skills(cancelled_on(&cancel))
            .await
            .unwrap()
            .text
            .as_deref(),
        Some("K")
    );
    assert_eq!(
        prompts
            .summary(cancelled_on(&cancel))
            .await
            .unwrap()
            .text
            .as_deref(),
        Some("S")
    );

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    for error in [
        prompts.base(cancelled_on(&cancelled)).await.unwrap_err(),
        prompts.skills(cancelled_on(&cancelled)).await.unwrap_err(),
        prompts.summary(cancelled_on(&cancelled)).await.unwrap_err(),
    ] {
        assert!(
            matches!(error, PromptSettingsError::Cancelled { .. }),
            "cancelled prompt reads report cancelled: {error}"
        );
    }

    let owner = settings
        .agent_set(
            AgentSet {
                source: "prompts".into(),
                scope: SettingsScope::User,
                pointer: "/base".into(),
                value: json!("OWNER"),
            },
            cancelled_on(&cancel),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(owner, SettingsFaceError::UserOnly { ref pointer } if pointer == "/base"),
        "{owner}"
    );

    server.shutdown();
}
