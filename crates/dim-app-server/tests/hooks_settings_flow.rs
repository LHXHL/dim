use dim_agent_capabilities::file_storage::FileStoragePlugin;
use dim_agent_runtime::Names;
use dim_agent_runtime::wait_active;
use dim_app_server::{
    methods::{ManagementMethods, ManagementMethodsPlugin},
    plugin_manager::hooks_settings::{
        HookSourcesRequest, HooksPluginRequest, HooksService, HooksSettingsPlugin,
        RegisterHooksPlugin,
    },
    settings::SettingsPlugin,
};
use rutis::Ctx;
use rutis::host::CtxHost;
use rutis_bridge::session::{HostDispatch, Value as RpcValue, host_key};
use rutis_loader::resolve::Build;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};
use tokio_util::sync::CancellationToken;

fn plugin(name: &str) -> HooksPluginRequest {
    HooksPluginRequest {
        plugin: name.into(),
    }
}

struct Fixture {
    root: Ctx,
    home: PathBuf,
    project: PathBuf,
    cancel: CancellationToken,
}
impl Fixture {
    async fn new() -> Self {
        let home =
            std::env::temp_dir().join(format!("dim-hooks-settings-{}", uuid::Uuid::new_v4()));
        let project = home.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(home.join(".dimcode")).unwrap();
        let home = fs::canonicalize(home).unwrap();
        let project = home.join("project");
        let root = Ctx::root().unwrap();
        let catalog = dim_app_server::catalog();
        let build = Build::default();
        let views = vec![
            root.plugin(FileStoragePlugin::new(vec![home.clone(), project.clone()])),
            root.plugin(SettingsPlugin::new(&Names::copy(&catalog, &build), 0, vec![1]).unwrap()),
            root.plugin(
                HooksSettingsPlugin::new(&Names::copy(&catalog, &build), Some(home.clone()))
                    .unwrap(),
            ),
            root.plugin(ManagementMethodsPlugin::typed(&catalog).unwrap()),
        ];
        let cancel = CancellationToken::new();
        wait_active(&root, &views, Duration::from_secs(5), &cancel)
            .await
            .unwrap();
        Self {
            root,
            home,
            project,
            cancel,
        }
    }

    async fn call(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, dim_agent_capabilities::methods::RpcError> {
        let table = self.root.get::<ManagementMethods>().unwrap();
        ManagementMethods::call(
            &table,
            method.to_owned(),
            params,
            None,
            self.cancel.clone(),
            |_| {},
        )
        .unwrap()
        .reply
        .await
        .unwrap()
    }

    async fn face(
        &self,
        method: &str,
        args: Vec<Value>,
    ) -> Result<Value, rutis_bridge::session::Error> {
        let face = self
            .root
            .get_at::<dyn HostDispatch>(&host_key("hooksService"))
            .unwrap();
        let args = args.into_iter().map(Into::into).collect();
        match face.invoke(method, RpcValue::List(args))? {
            RpcValue::Reference(reply) if reply.is_future() => reply.wait_async().await?.json(),
            value => value.json(),
        }
    }

    fn write_project(&self, document: Value) {
        fs::create_dir_all(self.project.join(".dimcode")).unwrap();
        fs::write(
            self.project.join(".dimcode/hooks.json"),
            serde_json::to_vec_pretty(&document).unwrap(),
        )
        .unwrap();
    }
}

fn handler(command: &str) -> Value {
    json!({"type": "command", "command": command})
}

fn documents(hooks: Value) -> Value {
    json!({"hooks": hooks})
}

#[tokio::test]
async fn catalog_reports_sources_states_and_never_reads_foreign_hook_files() {
    let fixture = Fixture::new().await;
    let catalog = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert_eq!(catalog["sources"][0]["source"], "user");
    assert_eq!(catalog["sources"][0]["state"], "missing");
    assert_eq!(catalog["hooks"], json!([]));

    for path in [
        fixture.project.join(".claude/settings.json"),
        fixture.home.join(".claude/settings.json"),
        fixture.project.join(".codex/hooks.json"),
        fixture.home.join(".codex/hooks.json"),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            serde_json::to_vec(&documents(json!({
                "Stop": [{"hooks": [handler("foreign")]}],
            })))
            .unwrap(),
        )
        .unwrap();
    }
    let catalog = fixture
        .call(
            "hooks.catalog",
            json!({"cwd": fixture.project.to_str().unwrap()}),
        )
        .await
        .unwrap();
    assert_eq!(catalog["hooks"], json!([]));
    let sources = catalog["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2, "{sources:?}");
    assert_eq!(sources[1]["source"], "project");
    assert_eq!(sources[1]["state"], "missing");

    fixture.write_project(documents(json!({
        "Stop": [{"hooks": [handler("notify")]}],
        "UserPromptSubmit": [{"hooks": [handler("prompt-check")]}],
        "PreToolUse": [{"matcher": "read", "hooks": [handler("guard")]}],
        "UnknownEvent": [{"hooks": [handler("ignored")]}],
    })));
    let catalog = fixture
        .call(
            "hooks.catalog",
            json!({"cwd": fixture.project.to_str().unwrap()}),
        )
        .await
        .unwrap();
    assert_eq!(catalog["sources"][1]["state"], "ok");
    assert_eq!(catalog["sources"][1]["enabled"], false);
    let hooks = catalog["hooks"].as_array().unwrap();
    assert_eq!(hooks.len(), 4, "{hooks:?}");
    let by_event = |event: &str| {
        hooks
            .iter()
            .find(|entry| entry["event"] == event)
            .unwrap_or_else(|| panic!("{event} is listed"))
    };
    assert_eq!(by_event("Stop")["state"], "ok");
    assert_eq!(by_event("Stop")["source"], "project");
    assert_eq!(by_event("UserPromptSubmit")["state"], "ok");
    assert_eq!(by_event("PreToolUse")["state"], "ok");
    assert_eq!(by_event("UnknownEvent")["state"], "unsupported");

    fs::write(fixture.project.join(".dimcode/hooks.json"), b"{ nope").unwrap();
    let catalog = fixture
        .call(
            "hooks.catalog",
            json!({"cwd": fixture.project.to_str().unwrap()}),
        )
        .await
        .unwrap();
    assert_eq!(catalog["sources"][1]["state"], "invalid");
    assert!(catalog["sources"][1]["message"].is_string());
    assert_eq!(catalog["hooks"], json!([]));
    fixture.root.shutdown().await.unwrap();
    fs::remove_dir_all(&fixture.home).unwrap();
}

#[tokio::test]
async fn project_hooks_stay_disabled_until_the_user_enables_them_and_edits_apply() {
    let fixture = Fixture::new().await;
    fixture.write_project(documents(json!({
        "Stop": [{"hooks": [handler("first")]}],
    })));
    let cwd = fixture.project.to_str().unwrap().to_owned();
    let catalog = fixture
        .call("hooks.catalog", json!({"cwd": cwd}))
        .await
        .unwrap();
    assert_eq!(catalog["sources"][1]["enabled"], false);
    let revision = catalog["projectsRevision"].as_str().unwrap().to_owned();

    let enabled = fixture
        .call(
            "hooks.set_enabled",
            json!({"cwd": cwd, "enabled": true, "expectedRevision": revision}),
        )
        .await
        .unwrap();
    let revision = enabled["revision"].as_str().unwrap().to_owned();
    let catalog = fixture
        .call("hooks.catalog", json!({"cwd": cwd}))
        .await
        .unwrap();
    assert_eq!(catalog["sources"][1]["enabled"], true);

    let stale = fixture
        .call(
            "hooks.set_enabled",
            json!({"cwd": cwd, "enabled": false, "expectedRevision": "missing"}),
        )
        .await
        .unwrap_err();
    assert_eq!(stale.data.as_ref().unwrap().app_error, "hooks_conflict");
    assert_eq!(
        fixture
            .call("hooks.catalog", json!({"cwd": cwd}))
            .await
            .unwrap()["sources"][1]["enabled"],
        true
    );

    fixture.write_project(documents(json!({
        "Stop": [{"hooks": [handler("second")]}],
    })));
    let catalog = fixture
        .call("hooks.catalog", json!({"cwd": cwd}))
        .await
        .unwrap();
    assert_eq!(catalog["hooks"][0]["command"], "second");
    assert_eq!(catalog["sources"][1]["enabled"], true);

    let disabled = fixture
        .call(
            "hooks.set_enabled",
            json!({"cwd": cwd, "enabled": false, "expectedRevision": revision}),
        )
        .await
        .unwrap();
    assert!(disabled["revision"].is_string());
    assert_eq!(
        fixture
            .call("hooks.catalog", json!({"cwd": cwd}))
            .await
            .unwrap()["sources"][1]["enabled"],
        false
    );
    assert!(fixture.project.join(".dimcode/hooks.json").exists());
    fixture.root.shutdown().await.unwrap();
    fs::remove_dir_all(&fixture.home).unwrap();
}

#[tokio::test]
async fn a_user_document_is_saved_with_revisions_and_reports_disable_all_hooks() {
    let fixture = Fixture::new().await;
    let missing = fixture.call("hooks.catalog", json!({})).await.unwrap()["userRevision"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(missing, "missing");
    let saved = fixture
        .call(
            "hooks.save",
            json!({
                "expectedRevision": missing,
                "document": documents(json!({
                    "SessionStart": [{"hooks": [handler("welcome")]}],
                    "PostToolUse": [{"matcher": "write|edit", "hooks": [handler("format")]}],
                })),
            }),
        )
        .await
        .unwrap();
    let revision = saved["revision"].as_str().unwrap().to_owned();
    assert_ne!(revision, missing);
    let catalog = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert_eq!(catalog["userRevision"], revision);
    assert_eq!(catalog["sources"][0]["state"], "ok");
    assert_eq!(catalog["hooks"].as_array().unwrap().len(), 2);
    assert_eq!(catalog["disableAllHooks"], false);
    assert_eq!(
        catalog["userDocument"]["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "welcome"
    );
    let written = fixture
        .call(
            "hooks.save",
            json!({
                "expectedRevision": catalog["userRevision"],
                "document": catalog["userDocument"],
            }),
        )
        .await
        .unwrap();
    let revision = written["revision"].as_str().unwrap().to_owned();
    let catalog = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert_eq!(catalog["hooks"].as_array().unwrap().len(), 2);

    let rejected = fixture
        .call(
            "hooks.save",
            json!({"expectedRevision": revision, "document": {"hooks": []}}),
        )
        .await
        .unwrap_err();
    assert_eq!(rejected.code, -32602);
    assert_eq!(
        fixture.call("hooks.catalog", json!({})).await.unwrap()["userRevision"],
        revision
    );

    let previous = revision.clone();
    let updated = fixture
        .call(
            "hooks.save",
            json!({
                "expectedRevision": revision,
                "document": {
                    "disableAllHooks": true,
                    "hooks": {"SessionStart": [{"hooks": [handler("welcome")]}]},
                },
            }),
        )
        .await
        .unwrap();
    let revision = updated["revision"].as_str().unwrap().to_owned();
    let catalog = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert_eq!(catalog["userRevision"], revision);
    assert_eq!(catalog["disableAllHooks"], true);
    let stale = fixture
        .call(
            "hooks.save",
            json!({"expectedRevision": previous, "document": {"hooks": {}}}),
        )
        .await
        .unwrap_err();
    assert_eq!(stale.data.as_ref().unwrap().app_error, "hooks_conflict");
    assert_eq!(
        fixture.call("hooks.catalog", json!({})).await.unwrap()["disableAllHooks"],
        true
    );
    fixture.root.shutdown().await.unwrap();
    fs::remove_dir_all(&fixture.home).unwrap();
}

#[tokio::test]
async fn plugin_documents_are_registered_listed_and_kept_by_their_owner() {
    let fixture = Fixture::new().await;
    let service = fixture.root.get::<HooksService>().unwrap();
    let dir = fixture.home.join("plugins/kit");
    fs::create_dir_all(&dir).unwrap();
    let document = documents(json!({
        "Stop": [{"hooks": [handler("guard")]}],
    }));

    fixture
        .face(
            "register",
            vec![json!({"plugin":"kit", "dir":dir, "document":document})],
        )
        .await
        .unwrap();
    assert!(service.refusal(plugin("kit")).is_none());
    assert_eq!(service.plugins().await.unwrap(), ["kit"]);
    assert_eq!(
        fixture.face("plugins", vec![]).await.unwrap(),
        json!(["kit"])
    );
    assert_eq!(
        fixture
            .face("refusal", vec![json!({"plugin":"kit"})])
            .await
            .unwrap(),
        Value::Null
    );
    let stored: Value =
        serde_json::from_slice(&fs::read(fixture.home.join("hooks-plugins.json")).unwrap())
            .unwrap();
    assert_eq!(
        stored["plugins"]["kit"]["dir"],
        dir.to_string_lossy().as_ref(),
        "{stored}"
    );
    assert_eq!(
        stored["plugins"]["kit"]["hooks"]["Stop"][0]["hooks"][0]["command"], "guard",
        "{stored}"
    );

    let cwd = fixture.project.to_str().unwrap().to_owned();
    let catalog = fixture
        .call("hooks.catalog", json!({"cwd": cwd}))
        .await
        .unwrap();
    let sources = catalog["sources"].as_array().unwrap();
    let names: Vec<&Value> = sources.iter().map(|source| &source["source"]).collect();
    assert_eq!(
        names,
        [&json!("user"), &json!("project"), &json!("plugin:kit")]
    );
    assert_eq!(sources[2]["enabled"], true);
    assert_eq!(sources[2]["state"], "ok");
    assert_eq!(sources[2]["path"], dir.to_string_lossy().as_ref());
    assert_eq!(catalog["hooks"][0]["source"], "plugin:kit");
    assert_eq!(catalog["hooks"][0]["event"], "Stop");
    assert_eq!(catalog["hooks"][0]["state"], "ok");

    let native_sources = service
        .sources(HookSourcesRequest { cwd: cwd.clone() })
        .await
        .unwrap();
    let wire_sources = fixture
        .face("sources", vec![json!({"cwd": cwd})])
        .await
        .unwrap();
    assert_eq!(
        wire_sources,
        serde_json::to_value(&native_sources).unwrap(),
        "hooksService.sources binding and wire return the same snapshot"
    );

    let kept = fs::read(fixture.home.join("hooks-plugins.json")).unwrap();
    let user_revision = catalog["userRevision"].as_str().unwrap().to_owned();
    fixture
        .call(
            "hooks.save",
            json!({"expectedRevision": user_revision, "document": documents(json!({
                "Stop": [{"hooks": [handler("user")]}],
            }))}),
        )
        .await
        .unwrap();
    fixture
        .call(
            "hooks.set_enabled",
            json!({"cwd": cwd, "enabled": true, "expectedRevision": catalog["projectsRevision"]}),
        )
        .await
        .unwrap();
    assert_eq!(
        fs::read(fixture.home.join("hooks-plugins.json")).unwrap(),
        kept,
        "a hooks.* method wrote hooks-plugins"
    );

    let refused = service
        .register(RegisterHooksPlugin {
            plugin: "broken".into(),
            dir: dir.to_string_lossy().into_owned(),
            document: json!({"hooks": []}),
        })
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("invalid hook document"),
        "{refused}"
    );
    let refusal = service.refusal(plugin("broken")).expect("the refusal");
    assert_eq!(refusal.detail, refused.to_string());
    assert_eq!(refusal.reason, refused.reason());
    let wire_error = fixture
        .face(
            "register",
            vec![json!({"plugin":"broken", "dir":dir, "document":{"hooks":[]}})],
        )
        .await
        .unwrap_err();
    assert_eq!(wire_error.code(), Some("invalid_document"), "{wire_error}");
    assert_eq!(
        wire_error.data().unwrap()["reason"],
        refused.reason().unwrap(),
        "{wire_error}"
    );
    assert_eq!(
        fixture
            .face("refusal", vec![json!({"plugin":"broken"})])
            .await
            .unwrap(),
        serde_json::to_value(service.refusal(plugin("broken"))).unwrap(),
        "the reason of a refused document crosses as data"
    );
    for extra in [json!({}), json!({"unexpected": true}), json!(["kit"])] {
        let malformed = fixture.face("plugins", vec![extra]).await.unwrap_err();
        assert!(
            malformed.to_string().contains("0 arguments"),
            "unexpected extra-argument error: {malformed}"
        );
    }
    let unknown_field = fixture
        .face(
            "refusal",
            vec![json!({"plugin": "kit", "unexpected": true})],
        )
        .await
        .unwrap_err();
    assert!(
        unknown_field.to_string().contains("unknown field"),
        "unexpected unknown-field error: {unknown_field}"
    );

    assert_eq!(service.plugins().await.unwrap(), ["kit"]);

    service
        .register(RegisterHooksPlugin {
            plugin: "kit".into(),
            dir: dir.to_string_lossy().into_owned(),
            document: documents(json!({"Stop": [{"hooks": [handler("second")]}]})),
        })
        .await
        .unwrap();
    let catalog = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert_eq!(catalog["hooks"][1]["command"], "second", "{catalog}");
    fixture
        .face("withdraw", vec![json!({"plugin":"kit"})])
        .await
        .unwrap();
    assert!(service.plugins().await.unwrap().is_empty());
    let catalog = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert_eq!(
        catalog["sources"],
        json!([{"source": "user", "enabled": true, "state": "ok"}]),
        "{catalog}"
    );
    assert_eq!(catalog["hooks"][0]["source"], "user", "{catalog}");
    fixture.root.shutdown().await.unwrap();
    fs::remove_dir_all(&fixture.home).unwrap();
}

#[tokio::test]
async fn register_callback_binds_lifetime_to_caller_ctx_and_lists_kind_and_truncations_in_catalog()
{
    use dim_agent_capabilities::hooks::{
        CallbackHookEvent, HookCallbackCancelled, HookCallbackEvent, HookCallbackReply,
        HookSourceId, HookTruncationEvent, OnFailure, ReadHookSources, RegisterHookCallback,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let fixture = Fixture::new().await;
    let service = fixture.root.get::<HooksService>().unwrap();
    let dir = fixture.home.join("plugins/security-pack");
    fs::create_dir_all(&dir).unwrap();
    service
        .register(RegisterHooksPlugin {
            plugin: "security-pack".into(),
            dir: dir.to_string_lossy().into_owned(),
            document: documents(json!({
                "PreToolUse": [{
                    "matcher": "exec",
                    "hooks": [{"type": "command", "command": "$DIM_PLUGIN_ROOT/guard.sh", "timeout": 10, "onFailure": "block"}],
                }],
            })),
        })
        .await
        .unwrap();

    let face = fixture
        .root
        .get_at::<dyn HostDispatch>(&host_key("hooksService"))
        .unwrap();
    let methods = face.methods().unwrap();
    assert!(
        methods.get("registerCallback").is_some(),
        "missing registerCallback on HostDispatch: {methods}"
    );
    let wire_no_caller = face
        .invoke(
            "registerCallback",
            RpcValue::List(vec![
                json!({
                    "plugin": "wire-plugin",
                    "event": "PostToolUse",
                    "matcher": "write|edit",
                    "timeoutMs": 3000,
                    "onFailure": "continue",
                })
                .into(),
                RpcValue::callback(|_| Ok(json!({}).into())),
            ]),
        )
        .unwrap_err();
    assert!(
        wire_no_caller
            .to_string()
            .contains("registerCallback needs the calling row's context"),
        "{wire_no_caller}"
    );

    let first_ctx = Ctx::root_with(tokio::runtime::Handle::current());
    let second_cmd_ctx = Ctx::root_with(tokio::runtime::Handle::current());
    let dual_dir_a = fixture.home.join("plugins/shared-pack-a");
    let dual_dir_b = fixture.home.join("plugins/shared-pack-b");
    fs::create_dir_all(&dual_dir_a).unwrap();
    fs::create_dir_all(&dual_dir_b).unwrap();
    service
        .register_runtime(
            &first_ctx,
            RegisterHooksPlugin {
                plugin: "shared-pack".into(),
                dir: dual_dir_a.to_string_lossy().into_owned(),
                document: documents(json!({
                    "PreToolUse": [{
                        "matcher": "exec",
                        "hooks": [{"type": "command", "command": "echo pre-caller-a"}],
                    }],
                })),
            },
        )
        .unwrap();
    service
        .register_runtime(
            &second_cmd_ctx,
            RegisterHooksPlugin {
                plugin: "shared-pack".into(),
                dir: dual_dir_b.to_string_lossy().into_owned(),
                document: documents(json!({
                    "Stop": [{
                        "hooks": [{"type": "command", "command": "echo stop-caller-b"}],
                    }],
                })),
            },
        )
        .unwrap();
    let dual_catalog = fixture.call("hooks.catalog", json!({})).await.unwrap();
    let dual_hooks = dual_catalog["hooks"].as_array().unwrap();
    assert!(
        dual_hooks.iter().any(|entry| {
            entry["source"] == "plugin:shared-pack"
                && entry["event"] == "PreToolUse"
                && entry["command"] == "echo pre-caller-a"
        }),
        "first caller command hook missing from catalog: {dual_hooks:?}"
    );
    assert!(
        dual_hooks.iter().any(|entry| {
            entry["source"] == "plugin:shared-pack"
                && entry["event"] == "Stop"
                && entry["command"] == "echo stop-caller-b"
        }),
        "second distinct caller command hook disappeared from catalog: {dual_hooks:?}"
    );
    second_cmd_ctx.shutdown().await.unwrap();

    let invalid_empty = service
        .register_callback(
            &first_ctx,
            RegisterHookCallback {
                plugin: "  ".into(),
                event: CallbackHookEvent::PostToolUse,
                matcher: None,
                timeout_ms: None,
                on_failure: None,
            },
            |_, _| Box::pin(async { Ok(HookCallbackReply::default()) }),
        )
        .unwrap_err();
    assert!(
        invalid_empty.to_string().contains("plugin name"),
        "{invalid_empty}"
    );
    let invalid_regex = service
        .register_callback(
            &first_ctx,
            RegisterHookCallback {
                plugin: "dim-lsp-bridge".into(),
                event: CallbackHookEvent::PostToolUse,
                matcher: Some("[unclosed".into()),
                timeout_ms: Some(3000),
                on_failure: None,
            },
            |_, _| Box::pin(async { Ok(HookCallbackReply::default()) }),
        )
        .unwrap_err();
    assert!(
        invalid_regex.to_string().contains("invalid hook matcher"),
        "{invalid_regex}"
    );
    let invalid_timeout = service
        .register_callback(
            &first_ctx,
            RegisterHookCallback {
                plugin: "dim-lsp-bridge".into(),
                event: CallbackHookEvent::PostToolUse,
                matcher: Some("write|edit".into()),
                timeout_ms: Some(0),
                on_failure: None,
            },
            |_, _| Box::pin(async { Ok(HookCallbackReply::default()) }),
        )
        .unwrap_err();
    assert!(
        invalid_timeout.to_string().contains("timeoutMs"),
        "{invalid_timeout}"
    );

    let first_calls = Arc::new(AtomicUsize::new(0));
    let first_counter = first_calls.clone();
    service
        .register_callback(
            &first_ctx,
            RegisterHookCallback {
                plugin: "dim-lsp-bridge".into(),
                event: CallbackHookEvent::PostToolUse,
                matcher: Some("write|edit".into()),
                timeout_ms: Some(3000),
                on_failure: Some(OnFailure::Continue),
            },
            move |_event, _cancelled| {
                let first_counter = first_counter.clone();
                Box::pin(async move {
                    first_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(HookCallbackReply {
                        additional_context: Some("v1".into()),
                        ..HookCallbackReply::default()
                    })
                })
            },
        )
        .unwrap();

    let catalog = fixture.call("hooks.catalog", json!({})).await.unwrap();
    let hooks = catalog["hooks"].as_array().unwrap();
    let cmd_hook = hooks
        .iter()
        .find(|entry| entry["source"] == "plugin:security-pack")
        .expect("command hook entry");
    assert_eq!(cmd_hook["kind"], "command");
    assert_eq!(cmd_hook["timeout"], 10);
    assert_eq!(cmd_hook["onFailure"], "block");

    let cb_hook = hooks
        .iter()
        .find(|entry| entry["source"] == "plugin:dim-lsp-bridge")
        .expect("callback hook entry");
    assert_eq!(cb_hook["kind"], "callback");
    assert_eq!(cb_hook["event"], "PostToolUse");
    assert_eq!(cb_hook["matcher"], "write|edit");
    assert_eq!(cb_hook["timeout"], 3);
    assert_eq!(cb_hook["timeoutMs"], 3000);
    assert_eq!(cb_hook["onFailure"], "continue");
    assert_eq!(cb_hook["state"], "ok");
    assert!(cb_hook["command"].is_null());

    let cb_source = catalog["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|source| source["source"] == "plugin:dim-lsp-bridge")
        .expect("callback plugin source");
    assert_eq!(cb_source["enabled"], true);
    assert_eq!(cb_source["state"], "ok");
    assert_eq!(catalog["truncations"]["count"], 0);

    service.record_truncation(HookTruncationEvent {
        source: HookSourceId::Plugin("superpowers".into()),
        event: "SessionStart".into(),
        bytes: 20_480,
        limit_bytes: 16_384,
    });
    let after_truncation = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert_eq!(after_truncation["truncations"]["count"], 1);
    assert_eq!(
        after_truncation["truncations"]["last"],
        json!({
            "source": "plugin:superpowers",
            "event": "SessionStart",
            "bytes": 20480,
            "limitBytes": 16384,
        })
    );

    let before_unload = service.callbacks();
    assert_eq!(before_unload.len(), 1);
    let first_lifetime = before_unload[0].lifetime.clone();
    assert!(!first_lifetime.is_cancelled());
    first_ctx.shutdown().await.unwrap();
    assert!(
        first_lifetime.is_cancelled(),
        "callback lifetime token must cancel on caller Ctx unload"
    );
    assert!(
        service.callbacks().is_empty(),
        "callback must auto-unregister when caller Ctx unloads"
    );

    let second_ctx = Ctx::root_with(tokio::runtime::Handle::current());
    let second_calls = Arc::new(AtomicUsize::new(0));
    let second_counter = second_calls.clone();
    service
        .register_callback(
            &second_ctx,
            RegisterHookCallback {
                plugin: "dim-lsp-bridge".into(),
                event: CallbackHookEvent::PostToolUse,
                matcher: Some("write|edit".into()),
                timeout_ms: Some(3000),
                on_failure: Some(OnFailure::Continue),
            },
            move |_event, _cancelled| {
                let second_counter = second_counter.clone();
                Box::pin(async move {
                    second_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(HookCallbackReply {
                        additional_context: Some("v2".into()),
                        ..HookCallbackReply::default()
                    })
                })
            },
        )
        .unwrap();

    let active = service.callbacks();
    assert_eq!(active.len(), 1, "reload must not leave duplicate callbacks");
    let reply = (active[0].callback)(
        HookCallbackEvent {
            event: CallbackHookEvent::PostToolUse,
            session_id: "s1".into(),
            cwd: fixture.project.to_string_lossy().into_owned(),
            permission_mode: "workspace-write".into(),
            branch_id: "main".into(),
            collaboration_role: "leader".into(),
            dim_source: "plugin:dim-lsp-bridge".into(),
            source: None,
            tool_name: Some("write".into()),
            tool_input: None,
            tool_use_id: None,
            turn_id: None,
            risk: None,
            permission_decision: None,
            tool_response: None,
            stop_hook_active: None,
        },
        HookCallbackCancelled::new(CancellationToken::new()),
    )
    .await
    .unwrap();
    assert_eq!(reply.additional_context.as_deref(), Some("v2"));
    assert_eq!(first_calls.load(Ordering::SeqCst), 0);
    assert_eq!(second_calls.load(Ordering::SeqCst), 1);

    second_ctx.shutdown().await.unwrap();
    assert!(service.callbacks().is_empty());
    let after_unload = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert!(
        !after_unload["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["source"] == "plugin:dim-lsp-bridge")
    );

    fixture.root.shutdown().await.unwrap();
    fs::remove_dir_all(&fixture.home).unwrap();
}

#[tokio::test]
async fn hooks_schema_validates_documents_and_plugin_registration_accepts_dollar_schema() {
    let schema_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../npm/schemas/hooks.schema.json");
    let schema: Value =
        serde_json::from_slice(&fs::read(&schema_path).expect("hooks.schema.json exists"))
            .expect("hooks.schema.json parses as JSON");
    let validator = jsonschema::draft202012::new(&schema)
        .expect("hooks.schema.json is a valid draft 2020-12 schema");

    let plugin_doc = json!({
        "$schema": "https://raw.githubusercontent.com/arcships/dim/main/npm/schemas/hooks.schema.json",
        "hooks": {
            "PreToolUse": [
                {
                    "matcher": "exec",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "$DIM_PLUGIN_ROOT/scripts/guard.sh",
                            "onFailure": "block"
                        }
                    ]
                }
            ]
        }
    });
    assert!(
        validator.is_valid(&plugin_doc),
        "valid plugin hooks.json failed schema validation: {:?}",
        validator.validate(&plugin_doc)
    );

    let full_doc = json!({
        "$schema": "https://raw.githubusercontent.com/arcships/dim/main/npm/schemas/hooks.schema.json",
        "disableAllHooks": false,
        "hooks": {
            "SessionStart": [{"matcher": "startup", "hooks": [{"type": "command", "command": "echo hi", "timeout": 15}]}],
            "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "check-prompt", "onFailure": "block"}]}],
            "PreToolUse": [{"matcher": "write|edit", "hooks": [{"type": "command", "command": "guard", "commandWindows": "guard.cmd"}]}],
            "PermissionRequest": [{"matcher": "*", "hooks": [{"type": "command", "command": "policy"}]}],
            "PostToolUse": [{"matcher": "write", "hooks": [{"type": "command", "command": "lint", "async": true}]}],
            "PostToolUseFailure": [{"hooks": [{"type": "command", "command": "report"}]}],
            "Stop": [{"hooks": [{"type": "command", "command": "verify", "onFailure": "continue"}]}],
            "Notification": [{"matcher": "permission_prompt", "hooks": [{"type": "command", "command": "notify"}]}]
        }
    });
    assert!(
        validator.is_valid(&full_doc),
        "full valid hooks.json failed schema validation: {:?}",
        validator.validate(&full_doc)
    );
    assert!(validator.is_valid(&json!({"disableAllHooks": true})));

    for invalid in [
        json!({"hooks": []}),
        json!({"hooks": {"UnknownEvent": [{"hooks": [{"type": "command", "command": "true"}]}]}}),
        json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "callback", "command": "true"}]}]}}),
        json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": ""}]}]}}),
        json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "command"}]}]}}),
        json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "true", "timeout": 0}]}]}}),
        json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "true", "onFailure": "warn"}]}]}}),
        json!({"$schema": 42, "hooks": {}}),
        json!({"unexpected": true, "hooks": {}}),
        json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true", "extra": 1}]}]}}),
    ] {
        assert!(
            !validator.is_valid(&invalid),
            "invalid hooks document unexpectedly passed schema validation: {invalid}"
        );
    }

    let fixture = Fixture::new().await;
    let service = fixture.root.get::<HooksService>().unwrap();
    let dir = fixture.home.join("plugins/schema-kit");
    fs::create_dir_all(&dir).unwrap();
    service
        .register(RegisterHooksPlugin {
            plugin: "schema-kit".into(),
            dir: dir.to_string_lossy().into_owned(),
            document: plugin_doc.clone(),
        })
        .await
        .unwrap();
    let catalog = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert!(
        catalog["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["source"] == "plugin:schema-kit" && entry["kind"] == "command"),
        "{catalog}"
    );
    let stored: Value =
        serde_json::from_slice(&fs::read(fixture.home.join("hooks-plugins.json")).unwrap())
            .unwrap();
    assert_eq!(
        stored["plugins"]["schema-kit"]["$schema"],
        "https://raw.githubusercontent.com/arcships/dim/main/npm/schemas/hooks.schema.json"
    );

    let saved = fixture
        .call(
            "hooks.save",
            json!({
                "expectedRevision": catalog["userRevision"],
                "document": plugin_doc,
            }),
        )
        .await
        .unwrap();
    assert!(saved["revision"].is_string());
    let catalog_after_save = fixture.call("hooks.catalog", json!({})).await.unwrap();
    assert_eq!(
        catalog_after_save["userDocument"]["$schema"],
        "https://raw.githubusercontent.com/arcships/dim/main/npm/schemas/hooks.schema.json"
    );

    fixture.root.shutdown().await.unwrap();
    fs::remove_dir_all(&fixture.home).unwrap();
}
