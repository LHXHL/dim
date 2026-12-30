use super::*;
use dim_agent_capabilities::file_storage::FileStoragePlugin;
use dim_agent_capabilities::host::CredentialVariables;
use dim_agent_capabilities::host_platform::{HostFacts, HostPlatform, ShellStatus};
use dim_agent_runtime::{Modules, wait_active};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_utf8_plugin_paths_are_refused_without_registering_mangled_roots() {
    let home = std::env::temp_dir().join(format!("plugin-non-utf8-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let valid_dir = home.join("valid-kit");
    let valid_skills = valid_dir.join("skills");
    std::fs::create_dir_all(valid_skills.join("review")).unwrap();
    std::fs::write(
        valid_skills.join("review/SKILL.md"),
        "---\nname: review\ndescription: Review\n---\nReview.",
    )
    .unwrap();
    let mcp_file = valid_dir.join("mcp.json");
    std::fs::write(
        &mcp_file,
        json!({"mcpServers": {"docs": {"command": "echo"}}}).to_string(),
    )
    .unwrap();
    let hooks_file = valid_dir.join("hooks.json");
    std::fs::write(
        &hooks_file,
        json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true"}]}]}})
            .to_string(),
    )
    .unwrap();

    let root = Ctx::root().unwrap();
    let catalog = crate::catalog();
    let names = Names::check(&catalog, &[], None);
    root.provide_as::<dim_agent_runtime::PartRegistry>(Arc::new(
        dim_agent_runtime::PartRegistry::default(),
    ))
    .unwrap();
    root.provide(CredentialVariables::new(Arc::new(BTreeSet::<String>::new)))
        .unwrap();
    let platform = HostPlatform::from_facts(
        HostFacts::from_process(ShellStatus::Unavailable {
            code: "test",
            reason: "test".into(),
        })
        .unwrap()
        .with_home(home.clone()),
    )
    .unwrap();
    root.provide_as::<HostPlatform>(Arc::new(platform)).unwrap();
    let mut builtins = Modules::new();
    let publication_name = crate::mcp::McpPublication::register(&mut builtins, &catalog).unwrap();
    let loader_plugin = rutis_loader::LoaderPlugin::new(builtins, Default::default());
    let loader = loader_plugin.handle();
    let loader_view = root.plugin(loader_plugin);
    let stop = CancellationToken::new();
    wait_active(&root, &[loader_view], Duration::from_secs(5), &stop)
        .await
        .unwrap();
    loader
        .reconcile(
            vec![rutis_loader::Layer::new(
                "assembly",
                vec![rutis_loader::Patch {
                    insert: Some(vec![json!({
                        "id": publication_name,
                        "name": publication_name
                    })]),
                    ..Default::default()
                }],
            )],
            None,
        )
        .await
        .unwrap();
    let views = [
        root.plugin(FileStoragePlugin::new(vec![home.clone()])),
        root.plugin(crate::settings::SettingsPlugin::new(&names, 0, vec![0]).unwrap()),
        root.plugin(crate::methods::ManagementMethodsPlugin::typed(&catalog).unwrap()),
        root.plugin(
            crate::plugin_manager::skills_management::SkillsCatalogPlugin::new(&names).unwrap(),
        ),
        root.plugin(crate::mcp::McpPlugin::new(&names, 0).unwrap()),
        root.plugin(
            crate::plugin_manager::hooks_settings::HooksSettingsPlugin::new(
                &names,
                Some(home.clone()),
            )
            .unwrap(),
        ),
    ];
    wait_active(&root, &views, Duration::from_secs(5), &stop)
        .await
        .unwrap();

    let owners = Owners::new(root.clone(), &names, Arc::default()).unwrap();
    let skills = root.get::<SkillsCatalog>().unwrap();
    let mcp = root.get::<McpService>().unwrap();
    let hooks = root.get::<HooksService>().unwrap();
    let all = [Kind::Skills, Kind::Mcp, Kind::Hooks];

    let valid_manifest = Manifest {
        name: "kit".into(),
        version: None,
        dependencies: None,
        code: None,
        skills: Some(valid_skills.clone()),
        mcp: Some(mcp_file.clone()),
        hooks: Some(hooks_file.clone()),
        ui: None,
    };
    let mut outcome = Outcome::default();
    owners
        .register("kit", &valid_dir, &valid_manifest, &all, &mut outcome)
        .await;
    assert!(outcome.refused.is_empty(), "{:?}", outcome.refused);
    assert_eq!(skills.plugins().await.unwrap(), ["kit"]);
    assert_eq!(mcp.plugins().await.unwrap(), ["kit"]);
    assert_eq!(hooks.plugins().await.unwrap(), ["kit"]);

    let non_utf8_dir = home.join(OsString::from_vec(b"plugin-\xff".to_vec()));
    let non_utf8_skills = home.join(OsString::from_vec(b"skills-\xff".to_vec()));
    let invalid_manifest = Manifest {
        name: "kit".into(),
        version: None,
        dependencies: None,
        code: None,
        skills: Some(non_utf8_skills),
        mcp: Some(mcp_file),
        hooks: Some(hooks_file),
        ui: None,
    };
    let mut rejected = Outcome::default();
    owners
        .register("kit", &non_utf8_dir, &invalid_manifest, &all, &mut rejected)
        .await;
    let refused_kinds: Vec<(Kind, Option<&'static str>)> = rejected
        .refused
        .iter()
        .map(|(kind, _, reason)| (*kind, *reason))
        .collect();
    assert_eq!(
        refused_kinds,
        vec![
            (Kind::Skills, Some("the path is not valid UTF-8")),
            (Kind::Mcp, Some("the path is not valid UTF-8")),
            (Kind::Hooks, Some("the path is not valid UTF-8")),
        ]
    );
    assert!(
        skills.plugins().await.unwrap().is_empty(),
        "non-UTF-8 skills root must withdraw prior registration instead of registering a mangled path"
    );
    assert!(
        mcp.plugins().await.unwrap().is_empty(),
        "non-UTF-8 MCP dir must withdraw prior registration instead of registering a mangled path"
    );
    assert!(
        hooks.plugins().await.unwrap().is_empty(),
        "non-UTF-8 hooks dir must withdraw prior registration instead of registering a mangled path"
    );
    let reported: Vec<(Kind, Option<&'static str>)> = owners
        .refused("kit", &invalid_manifest)
        .await
        .into_iter()
        .map(|(kind, _, reason)| (kind, reason))
        .collect();
    assert_eq!(reported, refused_kinds);

    stop.cancel();
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[test]
fn outside_instance_diagnostic_explains_part_registry_registration() {
    let message = unresolved_message(&LoaderError::OutsideInstance {
        name: "toolRegistry".into(),
        group: "session".into(),
    });
    assert!(message.contains("\"process\" scope"), "{message}");
    assert!(message.contains("\"toolRegistry\""), "{message}");
    assert!(message.contains("\"session\" scope"), "{message}");
    assert!(message.contains("\"partRegistry\""), "{message}");
    assert!(
        message.contains("partRegistry.registerDefinition(\"session\", ...)"),
        "{message}"
    );
}

#[test]
fn row_value_forwards_provides_when_non_empty() {
    let dir = Path::new("/plugins/sample");
    let empty = record::Code {
        runtime: record::CodeRuntime::Node,
        entry: dir.join("index.mjs"),
        inject: vec!["toolRegistry".into()],
        provides: Map::new(),
        instance_names: Map::new(),
        config: json!({}),
        isolated: false,
    };
    let omitted = row_value("sample", "sample", dir, "sample", &empty, json!({}));
    assert!(omitted.get("provides").is_none(), "{omitted}");

    let mut provides = Map::new();
    provides.insert("customService".into(), json!({"read": "sync"}));
    let with_provides = record::Code {
        provides: provides.clone(),
        ..empty
    };
    let emitted = row_value("sample", "sample", dir, "sample", &with_provides, json!({}));
    assert_eq!(emitted.get("provides"), Some(&Value::Object(provides)));
}
