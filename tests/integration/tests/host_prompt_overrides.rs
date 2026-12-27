use crate::local_support;

use dim_agent_capabilities::{
    prompt::settings::PromptSettings, prompt::sources::PromptSourcesConfig,
};
use local_support::*;
use std::sync::Arc;

async fn skills_instructions_wire(root: &rutis::Ctx) -> serde_json::Value {
    use rutis::host::CtxHost;
    let face = root
        .get_at::<dyn rutis_bridge::session::HostDispatch>(&rutis_bridge::session::host_key(
            "skillsCatalog",
        ))
        .expect("skillsCatalog data face");
    let reply = face
        .invoke("instructions", rutis_bridge::session::Value::List(vec![]))
        .unwrap();
    rutis_bridge::session::settle(reply)
        .await
        .unwrap()
        .json()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_overrides_replace_the_policy_texts() {
    let dirs = Dirs::new();
    let cwd = dirs.dir("root");
    dirs.write(
        &dirs.home.join(".agents/skills/review/SKILL.md"),
        &skill_file("review", "Review a diff", "REVIEW"),
    );
    let env = env(
        &dirs,
        Options {
            prompt_settings: Some(Arc::new(PromptSettings::fixed(
                Some("CUSTOM-BASE".into()),
                None,
                Some("CUSTOM-SKILLS".into()),
            ))),
            ..Options::default()
        },
    )
    .await;
    let session = env.session(&cwd, "SESSION-S").await.unwrap();
    run(&session, "hello").await;
    let sent = requests(&session).await;
    let system = system_text(sent.last().unwrap().system.as_deref().unwrap());
    assert!(system.contains("CUSTOM-BASE"), "{system}");
    assert!(!system.contains("You are DimAgent."), "{system}");
    assert!(system.contains("CUSTOM-SKILLS"), "{system}");
    assert!(!system.contains("<skills_instructions>"), "{system}");
    let last = sent.last().unwrap();
    assert!(
        last.tools
            .as_ref()
            .is_some_and(|tools| tools.iter().any(|tool| tool.name == "skill")),
        "the skill tool is still declared"
    );
    let text = request_text(last);
    assert!(text.contains("dim/skills/list"), "{text}");
    assert!(text.contains("review"), "{text}");
    assert_eq!(
        env.root
            .get::<dim_agent_capabilities::skills::SkillsCatalog>()
            .expect("the catalog face")
            .instructions()
            .await
            .as_deref(),
        Some("CUSTOM-SKILLS"),
        "skillsCatalog.instructions answers the operator's override"
    );
    assert_eq!(
        skills_instructions_wire(&env.root).await,
        serde_json::json!("CUSTOM-SKILLS"),
        "skillsCatalog.instructions wire call matches native"
    );
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_registered_but_missing_host_keeps_the_built_in_text() {
    let dirs = Dirs::new();
    let cwd = dirs.dir("root");
    let env = env(
        &dirs,
        Options {
            missing_settings_hosts: true,
            ..Options::default()
        },
    )
    .await;
    let session = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        env.session(&cwd, "SESSION-S"),
    )
    .await
    .expect("the Session opens without the host")
    .unwrap();
    run(&session, "hello").await;
    let sent = requests(&session).await;
    let system = system_text(sent.last().unwrap().system.as_deref().unwrap());
    assert!(system.contains("You are DimAgent."), "{system}");
    assert!(system.contains("<skills_instructions>"), "{system}");
    assert_eq!(
        env.root
            .get::<dim_agent_capabilities::skills::SkillsCatalog>()
            .expect("the catalog face")
            .instructions()
            .await,
        None,
        "no host override means null, and the built-in text stays"
    );
    assert_eq!(
        skills_instructions_wire(&env.root).await,
        serde_json::Value::Null,
        "skillsCatalog.instructions wire call returns null when absent"
    );
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn factory_texts_outrank_host_overrides() {
    let dirs = Dirs::new();
    let cwd = dirs.dir("root");
    let env = env(
        &dirs,
        Options {
            instructions: Some("FACTORY-SKILLS".into()),
            prompt_sources: Some(PromptSourcesConfig {
                base: Some("FACTORY-BASE".into()),
                ..Default::default()
            }),
            prompt_settings: Some(Arc::new(PromptSettings::fixed(
                Some("HOST-BASE".into()),
                None,
                Some("HOST-SKILLS".into()),
            ))),
            ..Options::default()
        },
    )
    .await;
    let session = env.session(&cwd, "SESSION-S").await.unwrap();
    run(&session, "hello").await;
    let sent = requests(&session).await;
    let system = system_text(sent.last().unwrap().system.as_deref().unwrap());
    assert!(system.contains("FACTORY-BASE"), "{system}");
    assert!(!system.contains("HOST-BASE"), "{system}");
    assert!(!system.contains("You are DimAgent."), "{system}");
    assert!(system.contains("FACTORY-SKILLS"), "{system}");
    assert!(!system.contains("HOST-SKILLS"), "{system}");
    assert_eq!(
        env.root
            .get::<dim_agent_capabilities::skills::SkillsCatalog>()
            .expect("the catalog face")
            .instructions()
            .await
            .as_deref(),
        Some("HOST-SKILLS"),
        "the face reports the operator's setting; the Session keeps its factory text"
    );
    env.agent.close().await.unwrap();
}
