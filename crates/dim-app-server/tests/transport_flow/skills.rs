//! `skills.catalog` reports where each entry was found, so a client groups
//! entries without reading the id (Skills page, management methods).
use super::*;

fn skill(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\nBody of {name}.\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_catalog_reports_the_source_of_every_entry() {
    use std::os::unix::fs::PermissionsExt;
    let home = std::path::PathBuf::from("/tmp").join(format!("dm-skills-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("rust")).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let project = home.join("project");
    std::fs::create_dir_all(project.join(".agents/skills/deploy")).unwrap();
    std::fs::write(
        project.join(".agents/skills/deploy/SKILL.md"),
        skill("deploy", "Deploys the project"),
    )
    .unwrap();
    let (server, _) = launch_with_agent(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let reply = client
        .rpc("skills.catalog", json!({"cwd": project.to_string_lossy()}))
        .await;
    assert_ok(&reply);
    let entries = reply["result"]["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("entries: {reply}"));
    let deploy = entries
        .iter()
        .find(|entry| entry["name"] == "deploy")
        .unwrap_or_else(|| panic!("deploy is listed: {reply}"));
    assert_eq!(deploy["source"], "project", "{reply}");
    assert!(
        deploy["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("workspace:")),
        "the id stays what the catalog reports: {reply}"
    );
    // The user root is the host's own home; whatever it holds, every entry
    // names the root it came from.
    for entry in entries {
        let source = entry["source"].as_str().unwrap_or_default();
        assert!(
            source == "user" || source == "project" || source.starts_with("plugin:"),
            "{entry}"
        );
    }
    server.shutdown();
    std::fs::remove_dir_all(&home).unwrap();
}

/// The shipped `modality` plugin is content only: its Skill is listed with
/// the manifest's description and the body teaches the CLI loop and the tool
/// fallback ([#2242]).
///
/// [#2242]: https://github.com/arcships/dim/issues/2242
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_shipped_modality_plugin_lists_its_skill() {
    use std::os::unix::fs::PermissionsExt;
    let home = std::path::PathBuf::from("/tmp")
        .join(format!("dm-modality-skill-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("rust")).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let plugin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../runtime/plugins/modality")
        .canonicalize()
        .unwrap();
    let defaults = home.join("defaults.json");
    std::fs::write(
        &defaults,
        json!({"plugins": {"modality": plugin}, "locked": ["PluginManager", "Rpc", "Transport"]})
            .to_string(),
    )
    .unwrap();
    let (server, _) = launch_with_agent(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            plugin_defaults: Some(defaults),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let reply = client.rpc("skills.catalog", json!({})).await;
    assert_ok(&reply);
    let entries = reply["result"]["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("entries: {reply}"));
    let modality = entries
        .iter()
        .find(|entry| entry["name"] == "modality")
        .unwrap_or_else(|| panic!("modality is listed: {reply}"));
    assert_eq!(modality["enabled"], true, "{modality}");
    assert!(
        modality["source"]
            .as_str()
            .is_some_and(|source| source.starts_with("plugin:")),
        "{modality}"
    );
    let path = modality["filePath"].as_str().expect("a file path");
    assert!(
        path.ends_with("runtime/plugins/modality/skills/modality/SKILL.md"),
        "{path}"
    );
    let body = std::fs::read_to_string(path).unwrap();
    assert!(body.contains("dimcode modality --json"), "{body}");
    assert!(body.contains("modality task wait"), "{body}");
    assert!(body.contains("`modality` tool"), "{body}");
    server.shutdown();
    std::fs::remove_dir_all(&home).unwrap();
}
