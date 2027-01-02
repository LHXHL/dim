use super::model_startup::{reasoning_provider, start_configured};
use super::*;
use dim_acp::{AcpGateway, Io};
use tokio::sync::oneshot;

#[path = "acp_v2/directories.rs"]
mod directories;
#[path = "acp_v2/tool_live.rs"]
mod tool_live;
#[path = "acp_v2/usage.rs"]
mod usage;

const BASE: &str = "http://127.0.0.1:1/v1";
const ROUTE: &str = "http://127.0.0.1:2/routed/v1";

#[path = "../fixtures/acp_peer.rs"]
mod peer;
pub(super) use peer::Peer;

fn next_switch(id: &str) -> impl Future<Output = ()> + use<> {
    let (switched, release) = dim_acp::lookup_gate::install(format!("switched:{id}"));
    async move {
        settled("gateway reconciliation", switched).await.unwrap();
        release.send(()).unwrap();
    }
}

impl Peer {
    pub(super) fn config_updates(&self) -> usize {
        self.config_update_options().count()
    }

    pub(super) fn config_update_options(&self) -> impl Iterator<Item = &Value> {
        self.updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "config_option_update")
            .map(|u| &u["configOptions"])
    }

    pub(super) async fn reject_setup(
        &mut self,
        method: &str,
        params: Value,
        wrong_attachment: bool,
    ) {
        self.updates.clear();
        let code = if wrong_attachment { -32001 } else { -32602 };
        let data = self.error(method, params, code).await;
        if wrong_attachment {
            assert_eq!(data["nativeAppError"], "session_invalid_input");
        }
        assert!(data.get("sessionId").is_none(), "{data}");
        assert!(self.updates.is_empty(), "{:?}", self.updates);
    }

    pub(super) async fn error(&mut self, method: &str, params: Value, code: i32) -> Value {
        let id = self.send(method, params).await;
        let frame = self.reply(id).await;
        assert_eq!(frame["error"]["code"], code, "{method}: {frame}");
        frame["error"]["data"].clone()
    }

    pub(super) async fn wait_update(&mut self, matches: impl Fn(&Value) -> bool) {
        while !self.updates.iter().any(&matches) {
            let frame = self.read().await;
            self.update(frame);
        }
    }

    pub(super) async fn observe_files(
        server: &RunningServer,
        session: &str,
        cwd: &std::path::Path,
    ) -> Self {
        let mut peer = Self::connect(server).await;
        peer.initialize().await;
        peer.ok("session/resume", json!({"sessionId":session,"cwd":cwd}))
            .await;
        peer
    }

    pub(super) async fn live_file_diff(&mut self) -> Value {
        self.wait_update(|u| {
            u["sessionUpdate"] == "tool_call_update" && u["status"] == "completed"
        })
        .await;
        let diff = self.updates.last().unwrap()["content"][1].clone();
        self.updates.clear();
        assert_eq!(diff["type"], "diff");
        diff
    }

    pub(super) async fn replay_files(
        &mut self,
        session: &str,
        cwd: &std::path::Path,
    ) -> Vec<Value> {
        self.updates.clear();
        self.ok(
            "session/resume",
            json!({"sessionId":session,"cwd":cwd,"replayFrom":{"type":"start"}}),
        )
        .await;
        self.updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "tool_call_update" && u["status"] == "completed")
            .map(|u| u["content"][1].clone())
            .collect()
    }
}

fn option<'a>(response: &'a Value, key: &str) -> &'a Value {
    response["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["configId"] == key)
        .unwrap_or_else(|| panic!("missing {key} in {response}"))
}

async fn assert_inactive(peer: &mut Peer, id: &str, model: &str) {
    assert_eq!(
        peer.error(
            "session/set_config_option",
            json!({"sessionId":id,"configId":"model","type":"id","value":model}),
            -32002,
        )
        .await,
        json!({"sessionId":id})
    );
}

async fn wait_for_execution_settings(server: &RunningServer, id: &str) {
    use dim_agent_capabilities::agent_loop::execution_prompt::SNAPSHOT_SOURCE;
    use dim_agent_types::InputBlock;

    let session = server.agent().unwrap().get_session(id).unwrap();
    let mut dispatched = session.dispatch_watch("main").unwrap();
    let marker = format!("<dim-state source=\"{SNAPSHOT_SOURCE}\">");
    settled("the new execution settings are applied", async {
        loop {
            let events = chain_events(&session, "main", ..).await.unwrap();
            let snapshot = events
                .iter()
                .rev()
                .take_while(|event| !matches!(event.kind, EventKind::PermissionChanged(_)))
                .find(|event| {
                    matches!(&event.kind, EventKind::InputMessage(data)
                        if data.blocks.iter().any(|block| matches!(block,
                            InputBlock::Raw { text, .. } if text.starts_with(&marker))))
                });
            if snapshot.is_some_and(|snapshot| {
                events.iter().any(|event| {
                    matches!(&event.kind, EventKind::InputApplied(data) if data.input_id == snapshot.id)
                })
            }) {
                return;
            }
            dispatched.changed().await.unwrap();
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_configuration_title_listing_close_and_delete() {
    let home = temp_dir("dim-acp-v2-session-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, true, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    let alpha = format!("{provider}/alpha");
    let beta = format!("{provider}/beta");
    let mut peer = Peer::connect(&server).await;
    let init = peer.initialize().await;
    let capabilities = &init["capabilities"]["session"];
    for feature in ["title", "delete", "options", "fork", "systemPrompt"] {
        assert_eq!(capabilities[feature], json!({}), "{init}");
    }
    assert_eq!(
        capabilities["prompt"],
        json!({"image":{},"embeddedContext":{}})
    );
    for absent in ["resume", "additionalDirectories"] {
        assert!(capabilities.get(absent).is_none(), "{init}");
    }
    assert!(!init.to_string().contains("goalControl"));
    assert_eq!(
        peer.error(
            "session/options",
            json!({"cwd":cwd,"sessionId":"missing"}),
            -32002
        )
        .await,
        json!({"sessionId":"missing"})
    );
    assert_inactive(&mut peer, "missing", &beta).await;
    for method in ["session/close", "session/delete"] {
        assert_eq!(
            peer.ok(method, json!({"sessionId":"missing"})).await,
            json!({})
        );
    }
    peer.error("session/list", json!({"cwd":"relative"}), -32602)
        .await;
    peer.error("session/new", json!({"cwd":"relative"}), -32602)
        .await;
    let extra = temp_dir("dim-acp-v2-extra-");
    let data = peer
        .error(
            "session/new",
            json!({"cwd":cwd,"additionalDirectories":[extra.path()]}),
            -32602,
        )
        .await;
    assert_eq!(data["code"], "unsupported_additional_directories");
    assert_eq!(
        native
            .rpc("session.summaries", json!({"includeClosed":true}))
            .await["result"],
        json!([])
    );
    let mode = json!({"configId":"mode","type":"id","value":"workspace-write"});
    peer.error(
        "session/new",
        json!({"cwd":cwd,"configOptions":[mode,mode]}),
        -32602,
    )
    .await;
    let opened = peer
        .ok(
            "session/new",
            json!({"cwd":cwd,"configOptions":[
                mode,{"configId":"model","type":"id","value":alpha},
                {"configId":"effort","type":"id","value":"low"},
                {"configId":"unknown","type":"id","value":"ignored"}
            ]}),
        )
        .await;
    assert_eq!(option(&opened, "mode")["currentValue"], "workspace-write");
    assert_eq!(option(&opened, "model")["currentValue"], alpha);
    assert_eq!(option(&opened, "effort")["currentValue"], "low");
    assert!(
        opened["availableCommands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cmd| cmd["name"] == "compact"),
        "{opened}"
    );
    assert!(opened.get("modes").is_none());
    assert!(
        peer.updates
            .iter()
            .all(|update| update["sessionUpdate"] != "available_commands_update")
    );
    let id = opened["sessionId"].as_str().unwrap();
    let session = json!({"sessionId":id});
    let mut reader = Peer::connect(&server).await;
    reader.initialize().await;
    reader
        .error(
            "session/resume",
            json!({"sessionId":id,"cwd":cwd,"configOptions":[mode,mode]}),
            -32602,
        )
        .await;
    let resumed = reader
        .ok(
            "session/resume",
            json!({"sessionId":id,"cwd":cwd,"configOptions":[
                {"configId":"mode","type":"id","value":"read-only"},
                {"configId":"unknown","type":"id","value":"ignored"}
            ]}),
        )
        .await;
    assert_eq!(option(&resumed, "mode")["currentValue"], "read-only");
    assert!(resumed.get("sessionId").is_none());
    assert!(resumed["availableCommands"].is_array());
    assert_eq!(reader.updates.len(), 1, "{:?}", reader.updates);
    assert_eq!(reader.updates[0]["state"], "idle");
    wait_for_execution_settings(&server, id).await;
    peer.wait_update(|u| u["sessionUpdate"] == "config_option_update")
        .await;
    peer.ok(
        "session/set_config_option",
        json!({"sessionId":id,"configId":"mode","type":"id","value":"workspace-write"}),
    )
    .await;
    wait_for_execution_settings(&server, id).await;
    peer.error(
        "session/set_config_option",
        json!({"sessionId":id,"configId":"mode","type":"boolean","value":true}),
        -32602,
    )
    .await;
    for (key, value) in [
        ("model", beta.as_str()),
        ("effort", "high"),
        ("mode", "read-only"),
    ] {
        peer.updates.clear();
        let changed = peer
            .ok(
                "session/set_config_option",
                json!({"sessionId":id,"configId":key,"type":"id","value":value}),
            )
            .await;
        assert_eq!(option(&changed, key)["currentValue"], value);
        reader
            .wait_update(|u| {
                u["sessionUpdate"] == "config_option_update"
                    && u["configOptions"] == changed["configOptions"]
            })
            .await;
        let current = peer
            .ok("session/options", json!({"cwd":cwd,"sessionId":id}))
            .await;
        assert_eq!(changed["configOptions"], current["configOptions"]);
    }
    reader.ok("session/list", json!({})).await;
    assert_eq!(reader.config_updates(), 4, "{:?}", reader.updates);
    reader.finish().await;
    let params = json!({"sessionId":id,"branchId":"main"});
    let adopted = native.rpc("session.model.get", params.clone()).await;
    assert_eq!(
        adopted["result"]["configuration"]["model"]["modelId"], "beta",
        "{adopted}"
    );
    assert_eq!(
        adopted["result"]["configuration"]["modelPreferences"]["reasoningEffort"], "high",
        "{adopted}"
    );
    assert_eq!(
        native.rpc("session.permission.get", params).await["result"]["policy"]["preset"],
        "read-only"
    );
    peer.error(
        "session/set_title",
        json!({"sessionId":id,"title":" "}),
        -32602,
    )
    .await;
    let title = peer
        .ok(
            "session/set_title",
            json!({"sessionId":id,"title":" First "}),
        )
        .await;
    assert_eq!(title, json!({"title":"First"}));
    let mut other = Peer::connect(&server).await;
    other.initialize().await;
    assert_eq!(other.ok("session/close", session.clone()).await, json!({}));
    let args = json!({"sessionId":id,"cwd":cwd});
    let current = peer.ok("session/options", args.clone()).await;
    peer.wait_update(|u| u["sessionUpdate"] == "session_info_update" && u["title"] == "First")
        .await;
    peer.updates.clear();
    wait_for_execution_settings(&server, id).await;
    let uses = server.uses(id);
    let before = native.rpc("session.summaries", json!({})).await;
    let loaded = other.ok("session/options", args.clone()).await;
    assert_eq!(loaded, current);
    assert!(other.updates.is_empty());
    assert_eq!(server.uses(id), uses);
    assert_eq!(
        native.rpc("session.summaries", json!({})).await["result"],
        before["result"]
    );
    assert_inactive(&mut other, id, &beta).await;
    assert_eq!(
        other
            .ok(
                "session/set_title",
                json!({"sessionId":id,"title":"Renamed"})
            )
            .await,
        json!({"title":"Renamed"})
    );
    peer.wait_update(|u| u["sessionUpdate"] == "session_info_update" && u["title"] == "Renamed")
        .await;
    assert_eq!(
        peer.updates.len(),
        1,
        "unexpected updates: {:?}",
        peer.updates
    );
    other.finish().await;
    let list = peer.ok("session/list", json!({"cwd":cwd})).await;
    assert_eq!(list["sessions"][0]["sessionId"], id, "{list}");
    assert_eq!(list["sessions"][0]["title"], "Renamed");
    assert_eq!(
        peer.ok("session/list", json!({"cwd":cwd.join("elsewhere")}))
            .await["sessions"],
        json!([])
    );
    assert_eq!(peer.ok("session/close", session.clone()).await, json!({}));
    assert_inactive(&mut peer, id, &beta).await;
    let agent = server.agent().unwrap();
    settled("unload after close", async {
        while agent.get_session(id).is_some() || server.has_session_slot(id) {
            server.unload_idle_sessions().await;
            tokio::task::yield_now().await;
        }
    })
    .await;
    peer.updates.clear();
    let before = native.rpc("session.summaries", json!({})).await;
    assert_ok(&before);
    peer.error(
        "session/options",
        json!({"sessionId":id,"cwd":cwd.parent().unwrap()}),
        -32602,
    )
    .await;
    let saved = peer.ok("session/options", args.clone()).await;
    assert_eq!(saved, current);
    assert!(peer.updates.is_empty());
    assert!(agent.get_session(id).is_none());
    assert!(!server.has_session_slot(id));
    assert_eq!(
        native.rpc("session.summaries", json!({})).await["result"],
        before["result"]
    );
    let resumed = peer.ok("session/resume", args.clone()).await;
    assert_eq!(resumed["configOptions"], saved["configOptions"]);
    peer.ok("session/close", session.clone()).await;
    assert_eq!(
        peer.ok("session/list", json!({})).await["sessions"][0]["sessionId"],
        id
    );
    assert_eq!(peer.ok("session/close", session.clone()).await, json!({}));
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let request = peer.send("session/delete", session.clone()).await;
            let reply = peer.reply(request).await;
            if reply.get("error").is_none() {
                assert_eq!(reply["result"], json!({}), "{reply}");
                break;
            }
            assert_eq!(
                reply["error"]["data"]["nativeAppError"], "session_active",
                "session/delete: {reply}"
            );
        }
    })
    .await
    .expect("session/delete did not succeed within 10 seconds after close");
    for method in ["session/delete", "session/close"] {
        assert_eq!(peer.ok(method, session.clone()).await, json!({}));
    }
    peer.error("session/options", args, -32002).await;
    assert_eq!(
        peer.ok("session/list", json!({})).await["sessions"],
        json!([])
    );
    assert_eq!(
        peer.error(
            "session/set_title",
            json!({"sessionId":id,"title":"Gone"}),
            -32002
        )
        .await,
        session
    );
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshotless_options_keep_an_unspecified_effort() {
    snapshotless_options(LegacyModel::Adopted(None), "provider-default").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshotless_options_keep_effort_from_the_recorded_protocol() {
    snapshotless_options(LegacyModel::Adopted(Some("low")), "low").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshotless_options_keep_initial_effort_without_an_adopted_model() {
    snapshotless_options(LegacyModel::Initial, "low").await;
}

enum LegacyModel {
    Initial,
    Adopted(Option<&'static str>),
}

async fn snapshotless_options(source: LegacyModel, expected: &str) {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure};
    use dim_app_server::agents::AgentIndex;

    let home = temp_dir("dim-acp-v2-legacy-");
    let cwd = home.path().canonicalize().unwrap();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(cwd.clone()),
            target_home: Some(cwd.join("native")),
            idle_unload_after: Duration::from_secs(3600),
            ..Default::default()
        },
    )
    .await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = uuid::Uuid::new_v4().to_string();
    super::default_effort::create_provider(
        &mut native,
        &provider,
        "openai-compatible",
        BASE,
        vec![super::default_effort::model(
            "alpha",
            Some("high"),
            &["low", "high"],
        )],
    )
    .await;
    let legacy = |effort: Option<&str>| dim_agent_types::ModelSelection {
        provider_id: provider.clone(),
        model_id: "alpha".into(),
        capability_snapshot: None,
        config: effort.map(|value| {
            serde_json::from_value(json!({
                "providerOptions":{"openai":{"reasoningEffort":value}}
            }))
            .unwrap()
        }),
        metadata: Some(
            serde_json::from_value(json!({"providerProtocol":"openai-responses"})).unwrap(),
        ),
    };
    let agent = server.agent().unwrap();
    let session = agent
        .create_session(
            dim_agent_runtime::SessionConfig {
                cwd: cwd.to_str().unwrap().into(),
                model: legacy(Some("low")),
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .unwrap();
    let id = session.id().to_owned();
    let index = server.service::<AgentIndex>().unwrap();
    index.insert_version(&id, index.default_agent_id(), 3);
    if let LegacyModel::Adopted(effort) = source {
        let prompt = session.line("main").unwrap().service::<Prompt>().unwrap();
        prompt
            .configure(PromptConfigure {
                model: Some(legacy(effort)),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let args = json!({"sessionId":id,"cwd":cwd});
    assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
    let stored = adopted_model(&mut native, &args).await;
    assert_eq!(
        stored.is_object(),
        matches!(source, LegacyModel::Adopted(_)),
        "{stored}"
    );
    assert!(stored.get("capabilitySnapshot").is_none(), "{stored}");
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let live = peer.ok("session/options", args.clone()).await;
    let preview = native.rpc("session.model.preview", args.clone()).await;
    assert_ok(&preview);
    assert_eq!(
        preview["result"].get("capabilitySnapshot").is_some(),
        matches!(source, LegacyModel::Initial),
        "{preview}"
    );
    drop((session, native));
    settled("unload legacy session", async {
        while agent.get_session(&id).is_some() {
            server.unload_idle_sessions().await;
            tokio::task::yield_now().await;
        }
    })
    .await;
    let cold = peer.ok("session/options", args.clone()).await;
    assert!(agent.get_session(&id).is_none());
    let resumed = peer.ok("session/resume", args).await;
    assert_eq!(option(&resumed, "effort")["currentValue"], expected);
    assert_eq!(live["configOptions"], cold["configOptions"]);
    assert_eq!(cold["configOptions"], resumed["configOptions"]);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_options_follow_the_default_branch_and_its_inheritance_cut() {
    let home = temp_dir("dim-acp-v2-saved-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    assert!(
        native
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.model.preview.session"))
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .fallback(super::model_startup::endpoint)
        .with_state(Default::default());
    let fixture = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider = reasoning_provider(&mut native, &base).await;
    let second = reasoning_provider(&mut native, BASE).await;
    let fresh = native
        .rpc("session.model.preview", json!({"cwd":cwd}))
        .await;
    assert_ok(&fresh);
    assert!(fresh["result"].get("agentId").is_none());
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let created = peer
        .ok(
            "session/new",
            json!({"cwd":cwd,"configOptions":[
                {"configId":"model","type":"id","value":format!("{provider}/alpha")},
                {"configId":"effort","type":"id","value":"low"},
                {"configId":"mode","type":"id","value":"read-only"}
            ]}),
        )
        .await;
    let id = created["sessionId"].as_str().unwrap();
    let args = json!({"sessionId":id,"cwd":cwd});
    for (key, value) in [
        ("agentId", json!("a")),
        ("model", json!({"provider":provider,"modelId":"alpha"})),
        ("modelPreferences", json!({})),
        ("startup", json!({})),
    ] {
        let mut mixed = args.clone();
        mixed[key] = value;
        let error = native.rpc("session.model.preview", mixed).await;
        assert_eq!(error["error"]["code"], -32602, "{error}");
    }
    let history = native
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&history);
    let child = native.rpc("session.branch_create", json!({
        "sessionId":id,"parentBranchId":"main","at":history["result"]["through"],"prompt":"child"
    })).await;
    assert_ok(&child);
    let line = json!({"sessionId":id,"branchId":child["result"]["branch"]["branchId"]});
    assert_ok(&native.rpc("session.idle", line.clone()).await);
    for (key, value) in [
        ("model", format!("{second}/beta")),
        ("mode", "workspace-write".into()),
    ] {
        peer.ok(
            "session/set_config_option",
            json!({
                "sessionId":id,"configId":key,"type":"id","value":value
            }),
        )
        .await;
    }
    peer.ok("session/close", json!({"sessionId":id})).await;
    assert_ok(&native.rpc("session.branch_set_default", line).await);
    let view = native.rpc("session.model.preview", args.clone()).await;
    assert_ok(&view);
    assert!(view["result"]["agentId"].is_string());
    assert_eq!(view["result"]["model"]["providerId"], provider);
    assert_eq!(view["result"]["modelPreferences"]["reasoningEffort"], "low");
    assert_eq!(view["result"]["permissionPolicy"]["preset"], "read-only");
    settled("unload branch", async {
        while server.agent().unwrap().get_session(id).is_some() {
            server.unload_idle_sessions().await;
            tokio::task::yield_now().await;
        }
    })
    .await;
    let preview = peer.ok("session/options", args.clone()).await;
    assert!(server.agent().unwrap().get_session(id).is_none());
    assert_eq!(
        option(&preview, "model")["currentValue"],
        format!("{provider}/alpha")
    );
    assert_eq!(option(&preview, "effort")["currentValue"], "low");
    assert_eq!(option(&preview, "mode")["currentValue"], "read-only");
    let resumed = peer.ok("session/resume", args).await;
    assert_eq!(preview["configOptions"], resumed["configOptions"]);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
    fixture.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_matches_creation_without_writing_a_session_or_leaking_a_route() {
    for routed in [false, true] {
        let home = temp_dir("dim-acp-v2-preview-");
        let cwd = home.path().canonicalize().unwrap();
        let server = start_configured(&cwd, false, ServerConfig::default()).await;
        let mut native = Client::new_version(&server, false, 3).await;
        let provider = reasoning_provider(&mut native, BASE).await;
        let mut peer = Peer::connect(&server).await;
        let init = peer.initialize().await;
        assert!(init["capabilities"]["session"].get("title").is_none());
        assert_eq!(init["capabilities"]["providers"], json!({}));
        let mut other = Peer::connect(&server).await;
        other.initialize().await;
        let args = json!({"cwd":cwd});
        let baseline = other.ok("session/options", args.clone()).await;
        if routed {
            peer.ok("providers/disable", json!({"providerId":provider}))
                .await;
            let error = peer.error("session/options", args.clone(), -32001).await;
            assert_eq!(error["nativeAppError"], "provider_route_disabled");
            assert_eq!(other.ok("session/options", args.clone()).await, baseline);
            peer.ok(
                "providers/set",
                json!({"providerId":provider,"apiType":"openai","baseUrl":ROUTE}),
            )
            .await;
            for (client, base) in [(&mut peer, ROUTE), (&mut other, BASE)] {
                let routes = client.ok("providers/list", json!({})).await;
                let active = routes["providers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["providerId"] == provider)
                    .unwrap();
                assert_eq!(active["current"]["baseUrl"], base);
            }
        }
        let preview = peer.ok("session/options", args.clone()).await;
        assert_eq!(preview, baseline);
        assert_eq!(
            option(&preview, "model")["options"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let efforts = &option(&preview, "effort")["options"];
        for value in ["provider-default", "low", "high"] {
            assert!(
                efforts
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["value"] == value),
                "{efforts}"
            );
        }
        assert_eq!(option(&preview, "mode")["currentValue"], "read-only");
        assert_eq!(
            peer.ok("session/list", json!({})).await["sessions"],
            json!([])
        );
        assert_eq!(
            native
                .rpc("session.summaries", json!({"includeClosed":true}))
                .await["result"],
            json!([])
        );
        assert!(server.agent().unwrap().sessions().is_empty());
        let opened = peer.ok("session/new", args).await;
        assert_eq!(preview["configOptions"], opened["configOptions"]);
        let id = &opened["sessionId"];
        let model = native
            .rpc(
                "session.model.get",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await;
        assert_ok(&model);
        if routed {
            assert_eq!(
                model["result"]["configuration"]["catalogProviderId"],
                provider
            );
        }
        assert_eq!(
            model["result"]["configuration"]["model"]["providerId"] != provider,
            routed,
            "{model}"
        );
        peer.ok("session/close", json!({"sessionId":id})).await;
        other.finish().await;
        peer.finish().await;
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_a_running_session_stops_the_request_and_releases_the_attachment() {
    use tokio::io::AsyncReadExt;
    let home = temp_dir("dim-acp-v2-running-");
    let server = start_configured(home.path(), false, ServerConfig::default()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut native = Client::new_version(&server, false, 3).await;
    reasoning_provider(&mut native, &base).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let opened = peer.ok("session/new", json!({"cwd":home.path()})).await;
    let id = opened["sessionId"].as_str().unwrap();
    assert!(server.uses(id) > 0);
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"hold this request"}),
            )
            .await,
    );
    let (stream, _) = settled("local inference request", listener.accept())
        .await
        .unwrap();
    let mut pending = BufReader::new(stream);
    let mut request = String::new();
    settled("HTTP request line", pending.read_line(&mut request))
        .await
        .unwrap();
    assert!(request.starts_with("POST "), "{request}");
    let mut observer = Peer::connect(&server).await;
    observer.initialize().await;
    let before = native.rpc("session.active", json!({})).await;
    let options = observer
        .ok("session/options", json!({"sessionId":id,"cwd":home.path()}))
        .await;
    assert_eq!(options["configOptions"], opened["configOptions"]);
    assert!(observer.updates.is_empty());
    assert_eq!(
        native.rpc("session.active", json!({})).await["result"],
        before["result"]
    );
    observer.finish().await;
    peer.updates.clear();
    assert_eq!(
        peer.ok("session/close", json!({"sessionId":id})).await,
        json!({})
    );
    assert!(peer.updates.iter().any(|u| u["stopReason"] == "cancelled"));
    let mut remaining = Vec::new();
    settled(
        "inference connection closed",
        pending.read_to_end(&mut remaining),
    )
    .await
    .unwrap();
    assert_eq!(
        native.rpc("session.active", json!({})).await["result"],
        json!([])
    );
    assert_eq!(server.uses(id), 0);
    assert!(server.agent().unwrap().get_session(id).is_some());
    peer.updates.clear();
    assert_eq!(
        peer.ok("session/list", json!({})).await["sessions"][0]["sessionId"],
        id
    );
    assert!(
        peer.updates.is_empty(),
        "updates after close: {:?}",
        peer.updates
    );
    let resume = json!({"sessionId":id,"cwd":home.path(),"replayFrom":{"type":"start"}});
    peer.ok("session/resume", resume.clone()).await;
    assert!(
        peer.updates
            .iter()
            .any(|u| u["content"][0]["text"] == "hold this request")
    );
    peer.ok("session/close", json!({"sessionId":id})).await;
    peer.finish().await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let restored = peer.ok("session/resume", resume.clone()).await;
    assert_eq!(restored["configOptions"], opened["configOptions"]);
    assert_eq!(
        peer.updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "replay_complete")
            .count(),
        1
    );
    peer.ok("session/close", json!({"sessionId":id})).await;
    assert_ok(&native.rpc("session.close", json!({"sessionId":id})).await);
    assert_eq!(
        peer.ok("session/list", json!({})).await["sessions"],
        json!([])
    );
    peer.updates.clear();
    peer.error("session/resume", resume, -32002).await;
    assert!(peer.updates.is_empty());
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_while_waiting_for_detach_answers_once() {
    let home = temp_dir("dim-acp-v2-stop-");
    let server = start_configured(home.path(), false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    reasoning_provider(&mut native, BASE).await;
    drop(native);
    let socket = UnixStream::connect(server.unix_path.as_ref().unwrap())
        .await
        .unwrap();
    let (read, mut write) = socket.into_split();
    let (bridge, transport) = tokio::io::duplex(65536);
    let (requests, mut replies) = tokio::io::split(bridge);
    let (observed, received) = oneshot::channel();
    let forward = tokio::spawn(async move {
        let mut observed = Some(observed);
        let mut close_id = None;
        let mut requests = BufReader::new(requests).lines();
        let mut responses = BufReader::new(read).lines();
        loop {
            tokio::select! {
                request = requests.next_line() => {
                    let Some(line) = request.unwrap() else { break };
                    let frame: Value = serde_json::from_str(&line).unwrap();
                    if frame["method"]=="session.detach" {
                        close_id = Some(frame["id"].clone());
                    }
                    write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
                }
                response = responses.next_line() => {
                    let Some(line) = response.unwrap() else { break };
                    let frame: Value = serde_json::from_str(&line).unwrap();
                    assert_ne!(frame["method"],"session.closed","detach must not close the native session");
                    if close_id.as_ref()==frame.get("id") && close_id.is_some() {
                        assert_ok(&frame);
                        observed.take().unwrap().send(()).unwrap();
                        continue;
                    }
                    replies.write_all(format!("{line}\n").as_bytes()).await.unwrap();
                }
            }
        }
    });
    let (reader, writer) = tokio::io::split(transport);
    let client = dim_client::Client::connect_io_with_features(
        reader,
        writer,
        dim_client::HandshakeConfig {
            profile: None,
            client_kind: "other",
            client_name: "AcpGateway",
            protocol_version: 3,
        },
        dim_acp::NATIVE_FEATURES,
    )
    .await
    .unwrap();
    let mut peer = Peer::mount(client, None).await;
    peer.initialize().await;
    let opened = peer.ok("session/new", json!({"cwd":home.path()})).await;
    let request = peer
        .send("session/close", json!({"sessionId":opened["sessionId"]}))
        .await;
    settled("native detach response", received).await.unwrap();
    let list = peer.ok("session/list", json!({})).await;
    assert_eq!(list["sessions"][0]["sessionId"], opened["sessionId"]);
    server.shutdown();
    settled("native EOF", forward).await.unwrap();
    let reply = peer.reply(request).await;
    assert_eq!(reply["error"]["code"], -32001, "{reply}");
    assert_eq!(reply["error"]["data"]["code"], "daemon_unavailable");
    peer.finish().await;
    server.join().await.unwrap();
}

async fn add_plain_model(native: &mut Client, name: &str) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    assert_ok(&native.rpc("provider.create",json!({
        "providerId":id, "displayName":"Plain", "enabled":true,
        "models":[{"modelId":name,"displayName":name,"status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(64000,2048)}],
        "connection":{"driverKind":"openai-compatible","baseUrl":ROUTE,"auth":{"type":"anonymous"}}
    })).await);
    id
}

async fn add_model_and_select(
    native: &mut Client,
    cwd: &std::path::Path,
    name: &str,
    selected: &str,
) -> String {
    let id = add_plain_model(native, name).await;
    assert_ok(
        &native
            .rpc(
                "provider.select",
                json!({"cwd":cwd,"providerId":selected,"modelId":"alpha"}),
            )
            .await,
    );
    id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_model_ids_preserve_current_efforts_in_preview() {
    let home = temp_dir("dim-acp-duplicate-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    let other = add_model_and_select(&mut native, &cwd, "alpha", &provider).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let preview = peer.ok("session/options", json!({"cwd":cwd})).await;
    let opened = peer.ok("session/new", json!({"cwd":cwd})).await;
    assert_eq!(preview["configOptions"], opened["configOptions"]);
    assert_eq!(
        option(&preview, "effort")["currentValue"],
        "provider-default"
    );
    let choices = option(&preview, "model");
    assert_eq!(choices["currentValue"], format!("{provider}/alpha"));
    for (source, id) in [
        (&provider, "alpha"),
        (&other, "alpha"),
        (&provider, "beta"),
        (&provider, "alpha"),
    ] {
        let value = format!("{source}/{id}");
        let row = choices["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["value"] == value)
            .unwrap();
        assert!(row["name"].as_str().unwrap().contains(source.as_str()));
        let changed = peer.ok(
            "session/set_config_option",
            json!({
                "sessionId":opened["sessionId"],"configId":"model","type":"id","value":row["value"]
            }),
        ).await;
        assert_eq!(option(&changed, "model")["currentValue"], value);
        let model = adopted_model(&mut native, &opened).await;
        assert_eq!(model["model"], json!({"providerId":source,"modelId":id}));
    }
    peer.error(
        "session/set_config_option",
        json!({"sessionId":opened["sessionId"],"configId":"model","type":"id","value":"alpha"}),
        -32602,
    )
    .await;
    peer.ok("session/close", json!({"sessionId":opened["sessionId"]}))
        .await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_model_ids_preserve_initial_effort() {
    let home = temp_dir("dim-acp-initial-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    add_model_and_select(&mut native, &cwd, "alpha", &provider).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let opened = peer
        .ok(
            "session/new",
            json!({"cwd":cwd,"configOptions":[
                {"configId":"effort","type":"id","value":"high"}
            ]}),
        )
        .await;
    assert_eq!(option(&opened, "effort")["currentValue"], "high");
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn temporary_stdio_capability_follows_server_policy_before_creation() {
    for disabled in [true, false] {
        let home = temp_dir("dim-acp-stdio-");
        let server = start_configured(
            home.path(),
            false,
            ServerConfig {
                mcp_disable_local_stdio: disabled,
                ..ServerConfig::default()
            },
        )
        .await;
        let mut native = Client::new_version(&server, false, 3).await;
        reasoning_provider(&mut native, BASE).await;
        let mut peer = Peer::connect(&server).await;
        let init = peer.initialize().await;
        let mcp = &init["capabilities"]["session"]["mcp"];
        assert_eq!(mcp["http"], json!({}), "{init}");
        assert!(mcp.get("sse").is_none(), "{init}");
        peer.error(
            "session/new",
            json!({
                "cwd":home.path(),
                "mcpServers":[{"type":"sse","name":"events","url":"http://127.0.0.1:9/sse","headers":[]}]
            }),
            -32602,
        )
        .await;
        assert_eq!(
            native
                .rpc("session.summaries", json!({"includeClosed":true}))
                .await["result"],
            json!([])
        );
        if disabled {
            peer.error(
                "session/new",
                json!({
                    "cwd":home.path(),
                    "mcpServers":[{"type":"stdio","name":"disabled","command":"/unused"}]
                }),
                -32602,
            )
            .await;
            assert_eq!(
                native
                    .rpc("session.summaries", json!({"includeClosed":true}))
                    .await["result"],
                json!([])
            );
        }
        assert_eq!(mcp.get("stdio").is_some(), !disabled, "{init}");
        assert_eq!(
            native
                .features
                .as_array()
                .unwrap()
                .contains(&json!("mcp.temporary.stdio")),
            !disabled
        );
        peer.finish().await;
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_model_bypasses_a_disabled_default_route() {
    let home = temp_dir("dim-acp-explicit-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    let plain = add_model_and_select(&mut native, &cwd, "gamma", &provider).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let preview = peer.ok("session/options", json!({"cwd":cwd})).await;
    assert_eq!(
        option(&preview, "model")["currentValue"],
        format!("{provider}/alpha")
    );
    assert!(
        option(&preview, "model")["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["value"] == format!("{plain}/gamma"))
    );
    peer.ok("providers/disable", json!({"providerId":provider}))
        .await;
    let opened = peer
        .ok(
            "session/new",
            json!({"cwd":cwd,"configOptions":[
                {"configId":"model","type":"id","value":format!("{plain}/gamma")},
                {"configId":"effort","type":"id","value":"high"}
            ]}),
        )
        .await;
    assert_eq!(
        option(&opened, "model")["currentValue"],
        format!("{plain}/gamma")
    );
    let adopted = native
        .rpc(
            "session.model.get",
            json!({"sessionId":opened["sessionId"],"branchId":"main"}),
        )
        .await;
    assert_eq!(
        adopted["result"]["configuration"]["model"]["providerId"],
        plain
    );
    assert!(adopted["result"]["configuration"]["modelPreferences"]["reasoningEffort"].is_null());
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fixed_model_options_apply_only_mode_on_create_resume_and_fork() {
    let home = temp_dir("dim-acp-fixed-");
    let cwd = home.path().canonicalize().unwrap();
    let mut config = ServerConfig::default();
    let models = super::agent_models::configured_models();
    config.session_defaults.model.provider_id = models.default_model().provider_id.clone();
    config.session_defaults.model.model_id = models.default_model().model_id.clone();
    config.model_catalog = Some(models);
    config.target_home = Some(cwd.join("native"));
    config.session_defaults.permission_policy.preset =
        dim_agent_types::PermissionPreset::WorkspaceWrite;
    config.session_defaults.permission_policy.disallowed_tools = vec!["write".into()];
    let server = launch(Arc::new(MockTools), config).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let features = native.features.as_array().unwrap();
    assert!(!features.contains(&json!("provider.models.query")));
    for method in [
        "session.model.preview",
        "session.permission.get",
        "session.permission.update",
    ] {
        assert!(features.contains(&json!(method)), "{method}");
    }
    let args = json!({"cwd":cwd});
    let defaults = native.rpc("session.model.preview", args.clone()).await;
    assert_eq!(
        defaults["result"]["permissionPolicy"]["preset"], "workspace-write",
        "{defaults}"
    );

    let mut peer = Peer::connect(&server).await;
    let init = peer.initialize().await;
    assert_eq!(
        init["capabilities"]["session"]["options"],
        json!({}),
        "{init}"
    );
    let preview = peer.ok("session/options", args.clone()).await;
    assert_eq!(preview["configOptions"].as_array().unwrap().len(), 1);
    assert_eq!(
        option(&preview, "mode")["currentValue"],
        defaults["result"]["permissionPolicy"]["preset"]
    );
    let mode = json!({"configId":"mode","type":"id","value":"read-only"});
    peer.error(
        "session/new",
        json!({"cwd":cwd,"configOptions":[mode,mode]}),
        -32602,
    )
    .await;
    assert_eq!(
        peer.ok("session/list", json!({})).await["sessions"],
        json!([])
    );

    let opened = peer.ok("session/new", args).await;
    assert_eq!(preview["configOptions"], opened["configOptions"]);
    let options = json!([
        {"configId":"model","type":"id","value":"missing/model"},
        {"configId":"effort","type":"id","value":"high"}, mode
    ]);
    let id = &opened["sessionId"];
    let original = native
        .rpc(
            "session.permission.get",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert_eq!(
        original["result"]["policy"],
        defaults["result"]["permissionPolicy"]
    );
    peer.ok("session/close", json!({"sessionId":id})).await;
    for method in ["session/new", "session/fork", "session/resume"] {
        let mut params = json!({"cwd":cwd,"configOptions":options});
        if method != "session/new" {
            params["sessionId"] = id.clone();
        }
        let result = peer.ok(method, params).await;
        assert_eq!(result["configOptions"].as_array().unwrap().len(), 1);
        assert_eq!(option(&result, "mode")["currentValue"], "read-only");
        let target = if method == "session/resume" {
            id
        } else {
            &result["sessionId"]
        };
        let policy = native
            .rpc(
                "session.permission.get",
                json!({"sessionId":target,"branchId":"main"}),
            )
            .await;
        assert_eq!(
            policy["result"]["policy"]["preset"], "read-only",
            "{method}: {policy}"
        );
        assert_eq!(
            policy["result"]["policy"]["disallowedTools"],
            json!(["write"])
        );
        if method == "session/new" {
            assert_eq!(policy["result"]["version"], original["result"]["version"]);
        }
    }
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initial_mode_preserves_default_tool_rules() {
    let home = temp_dir("dim-acp-mode-");
    let mut config = ServerConfig::default();
    config.session_defaults.permission_policy.allowed_tools = vec!["read".into()];
    config.session_defaults.permission_policy.disallowed_tools = vec!["write".into()];
    let server = start_configured(home.path(), false, config).await;
    let mut native = Client::new_version(&server, false, 3).await;
    reasoning_provider(&mut native, BASE).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let preview = peer.ok("session/options", json!({"cwd":home.path()})).await;
    for mode in [
        option(&preview, "mode")["currentValue"].clone(),
        json!("workspace-write"),
    ] {
        let opened = peer
            .ok(
                "session/new",
                json!({"cwd":home.path(),"configOptions":[
                    {"configId":"mode","type":"id","value":mode}
                ]}),
            )
            .await;
        let policy = native
            .rpc(
                "session.permission.get",
                json!({"sessionId":opened["sessionId"],"branchId":"main"}),
            )
            .await;
        assert_eq!(
            policy["result"]["policy"],
            json!({"preset":mode,"allowedTools":["read"],"disallowedTools":["write"]})
        );
    }
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[path = "acp_v2/prompts.rs"]
mod prompts;

const ROUTED_MODEL: &str = "accounts/fireworks/models/nemotron-3-ultra-nvfp4";

async fn profile_for(native: &mut Client, provider: &str, model: &str) -> String {
    let profile = native
        .rpc(
            "agent.create",
            json!({"profile":{
                "name":"routed","description":"fixture","tools":[],
                "model":{"providerId":provider,"modelId":model}
            }}),
        )
        .await;
    assert_ok(&profile);
    profile["result"]["agentId"].as_str().unwrap().to_owned()
}

async fn routed_peer(server: &RunningServer, native: &mut Client) -> Peer {
    let view = native
        .rpc("provider.management", json!({"providerId":"fireworks"}))
        .await;
    assert_ok(&view);
    let version = &view["result"]["providers"][0]["version"];
    assert_ok(
        &native
            .rpc(
                "provider.update",
                json!({
                    "providerId":"fireworks","expectedVersion":version,
                    "patch":{"enabled":true,"credential":{"action":"set","value":"fixture-key"}}
                }),
            )
            .await,
    );
    let id = profile_for(native, "fireworks", ROUTED_MODEL).await;
    let mut peer = Peer::connect_as(server, Some(id)).await;
    peer.initialize().await;
    peer.ok(
        "providers/set",
        json!({
            "providerId":"fireworks","apiType":"openai","baseUrl":ROUTE
        }),
    )
    .await;
    peer
}

async fn adopted_model(native: &mut Client, opened: &Value) -> Value {
    let reply = native
        .rpc(
            "session.model.get",
            json!({
                "sessionId":opened["sessionId"],"branchId":"main"
            }),
        )
        .await;
    assert_ok(&reply);
    reply["result"]["configuration"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routed_model_efforts_match_creation_and_accept_initial_high() {
    let home = temp_dir("dim-acp-routed-effort-");
    let server = start_configured(home.path(), false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let mut peer = routed_peer(&server, &mut native).await;
    let args = json!({"cwd":home.path()});
    let preview = peer.ok("session/options", args.clone()).await;
    let opened = peer.ok("session/new", args).await;
    let high = peer
        .ok(
            "session/new",
            json!({
                "cwd":home.path(),"configOptions":[{"configId":"effort","type":"id","value":"high"}]
            }),
        )
        .await;
    let adopted = adopted_model(&mut native, &high).await;
    assert_eq!(adopted["catalogProviderId"], "fireworks");
    assert_eq!(adopted["model"]["modelId"], ROUTED_MODEL);
    assert_eq!(
        preview["configOptions"], opened["configOptions"],
        "{adopted}"
    );
    let efforts = option(&preview, "effort");
    assert!(
        efforts["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["value"] == "high")
    );
    assert_eq!(option(&high, "effort")["currentValue"], "high");
    assert_eq!(adopted["modelPreferences"]["reasoningEffort"], "high");
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routed_model_id_keeps_its_provider_at_creation_and_on_reselection() {
    let home = temp_dir("dim-acp-routed-id-");
    let server = start_configured(home.path(), false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    add_plain_model(&mut native, ROUTED_MODEL).await;
    let mut peer = routed_peer(&server, &mut native).await;
    let opened = peer.ok("session/new", json!({"cwd":home.path()})).await;
    let before = adopted_model(&mut native, &opened).await;
    let preview = peer.ok("session/options", json!({"cwd":home.path()})).await;
    let selected = option(&preview, "model");
    let value = &selected["currentValue"];
    assert_eq!(value, &format!("fireworks/{ROUTED_MODEL}"));
    assert!(
        selected["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["value"] == *value)
    );
    let choice = json!({"configId":"model","type":"id","value":value});
    let initial = peer
        .ok(
            "session/new",
            json!({"cwd":home.path(),"configOptions":[choice]}),
        )
        .await;
    let selected = adopted_model(&mut native, &initial).await;
    let reselected = peer
        .ok(
            "session/set_config_option",
            json!({
                "sessionId":opened["sessionId"],"configId":"model","type":"id","value":value
            }),
        )
        .await;
    assert_eq!(reselected["configOptions"], opened["configOptions"]);
    let updated = adopted_model(&mut native, &opened).await;
    for model in [&before, &selected, &updated] {
        assert_eq!(model["model"]["modelId"], ROUTED_MODEL);
        assert_eq!(
            model["catalogProviderId"], "fireworks",
            "{before} {selected} {updated}"
        );
    }
    peer.ok("session/close", json!({"sessionId":opened["sessionId"]}))
        .await;
    assert!(peer.updates.is_empty(), "{:?}", peer.updates);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_rebinds_an_expired_route_even_for_the_same_model_id() {
    let home = temp_dir("dim-acp-rebind-");
    let server = start_configured(home.path(), false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    let route = json!({"providerId":provider,"connection":{
        "apiFormat":"openai-compatible","baseUrl":ROUTE
    }});
    assert_ok(&native.rpc("provider.routes.set", route).await);
    let created = native
        .rpc(
            "session.create",
            json!({
                "cwd":home.path(),"model":{"provider":provider,"modelId":"alpha"}
            }),
        )
        .await;
    assert_ok(&created);
    let opened = &created["result"];
    let before = adopted_model(&mut native, opened).await;
    assert_eq!(before["catalogProviderId"], provider);
    assert_ne!(before["model"]["providerId"], provider);
    drop(native);
    server.shutdown();
    server.join().await.unwrap();

    let server = start_configured(home.path(), false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let mut peer = Peer::connect(&server).await;
    let init = peer
        .ok(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await;
    assert_eq!(init["protocolVersion"], 1);
    let params = json!({"sessionId":opened["sessionId"],"configId":"model","value":"alpha"});
    peer.ok("session/set_config_option", params.clone()).await;
    let after = adopted_model(&mut native, opened).await;
    assert_eq!(
        after["model"],
        json!({"providerId":provider,"modelId":"alpha"})
    );
    assert!(after.get("catalogProviderId").is_none());
    let refused = peer
        .error("session/set_config_option", params, -32001)
        .await;
    assert_eq!(refused["nativeAppError"], "provider_route_not_expired");
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_resume_rebinds_an_expired_route_on_real_server() {
    let home = temp_dir("dim-acp-v2-rebind-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    let route = json!({"providerId":provider,"connection":{
        "apiFormat":"openai-compatible","baseUrl":ROUTE
    }});
    assert_ok(&native.rpc("provider.routes.set", route).await);
    let created = native
        .rpc(
            "session.create",
            json!({
                "cwd":cwd,"model":{"provider":provider,"modelId":"alpha"}
            }),
        )
        .await;
    assert_ok(&created);
    let opened = &created["result"];
    let before = adopted_model(&mut native, opened).await;
    assert_eq!(before["catalogProviderId"], provider);
    assert_ne!(before["model"]["providerId"], provider);
    drop(native);
    server.shutdown();
    server.join().await.unwrap();

    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let session_id = opened["sessionId"].as_str().unwrap();

    let preview = peer
        .ok("session/options", json!({"sessionId":session_id,"cwd":cwd}))
        .await;
    assert_eq!(
        option(&preview, "model")["currentValue"],
        format!("{provider}/alpha")
    );
    assert!(server.agent().unwrap().get_session(session_id).is_none());
    let unrecovered = peer
        .error(
            "session/resume",
            json!({"sessionId":session_id,"cwd":cwd}),
            -32001,
        )
        .await;
    assert_eq!(unrecovered["nativeAppError"], "provider_route_unavailable");

    let bad_model = peer
        .error(
            "session/resume",
            json!({
                "sessionId":session_id,
                "cwd":cwd,
                "configOptions":[{"configId":"model","type":"id","value":format!("{provider}/missing")}]
            }),
            -32001,
        )
        .await;
    assert_eq!(bad_model["nativeAppError"], "provider_route_unavailable");

    let target = format!("{provider}/alpha");
    let resumed = peer
        .ok(
            "session/resume",
            json!({
                "sessionId":session_id,
                "cwd":cwd,
                "configOptions":[{"configId":"model","type":"id","value":target}]
            }),
        )
        .await;
    assert_eq!(option(&resumed, "model")["currentValue"], target);
    let after = adopted_model(&mut native, opened).await;
    assert_eq!(
        after["model"],
        json!({"providerId":provider,"modelId":"alpha"})
    );
    assert!(after.get("catalogProviderId").is_none());
    peer.ok("session/close", json!({"sessionId":session_id}))
        .await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previewed_model_ignores_an_unrelated_project_login() {
    let home = temp_dir("dim-acp-login-");
    let cwd = home.path().canonicalize().unwrap();
    let (row, logout) = super::managed_provider::account_with_logout();
    let server = start_configured(
        &cwd,
        false,
        ServerConfig {
            managed_provider: Some(row),
            ..Default::default()
        },
    )
    .await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    let id = profile_for(&mut native, &provider, "alpha").await;
    assert_ok(
        &native
            .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
            .await,
    );
    assert_ok(
        &native
            .rpc(
                "provider.select",
                json!({
                    "cwd":cwd,"providerId":"managed-fixture","modelId":"fixture-model"
                }),
            )
            .await,
    );
    logout();
    let mut peer = Peer::connect_as(&server, Some(id)).await;
    peer.initialize().await;
    let preview = peer.ok("session/options", json!({"cwd":cwd})).await;
    let model =
        json!({"configId":"model","type":"id","value":option(&preview,"model")["currentValue"]});
    let high = json!({"configId":"effort","type":"id","value":"high"});
    peer.error("session/new", json!({"cwd":cwd}), -32000).await;
    for options in [json!([model, high]), json!([high])] {
        let opened = peer
            .ok("session/new", json!({"cwd":cwd,"configOptions":options}))
            .await;
        let actual = adopted_model(&mut native, &opened).await;
        assert_eq!(
            actual["model"],
            json!({"providerId":provider,"modelId":"alpha"})
        );
        assert_eq!(actual["modelPreferences"]["reasoningEffort"], "high");
    }
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previewed_model_survives_a_project_change_before_create() {
    let home = temp_dir("dim-acp-change-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    let other = add_plain_model(&mut native, "gamma").await;
    let selected = native
        .rpc(
            "provider.select",
            json!({"cwd":cwd,"providerId":provider,"modelId":"alpha"}),
        )
        .await;
    assert_ok(&selected);
    let change = json!({"cwd":cwd,"providerId":other,"modelId":"gamma","expectedVersion":selected["result"]["version"]});
    let socket = UnixStream::connect(server.unix_path.as_ref().unwrap())
        .await
        .unwrap();
    let (reader, mut writer) = socket.into_split();
    let (requests, requests_out) = tokio::io::duplex(65536);
    let (sent, observed) = oneshot::channel();
    let mut editor = Client::new_version(&server, false, 3).await;
    let forward = tokio::spawn(async move {
        let mut sent = Some(sent);
        let mut lines = BufReader::new(requests).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["method"] == "session.create" {
                assert_ok(&editor.rpc("provider.select", change.clone()).await);
                sent.take()
                    .unwrap()
                    .send(frame["params"]["model"].clone())
                    .unwrap();
            }
            writer
                .write_all(format!("{line}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let client = dim_client::Client::connect_io_with_features(
        reader,
        requests_out,
        dim_client::HandshakeConfig {
            profile: None,
            client_kind: "other",
            client_name: "AcpGateway",
            protocol_version: 3,
        },
        dim_acp::NATIVE_FEATURES,
    )
    .await
    .unwrap();
    let mut peer = Peer::mount(client, None).await;
    peer.initialize().await;
    let preview = peer.ok("session/options", json!({"cwd":cwd})).await;
    let value = &option(&preview, "model")["currentValue"];
    let opened = peer
        .ok(
            "session/new",
            json!({"cwd":cwd,"configOptions":[
                {"configId":"model","type":"id","value":value}
            ]}),
        )
        .await;
    let model = adopted_model(&mut native, &opened).await;
    let sent = settled("explicit creation model", observed).await.unwrap();
    assert_eq!(
        model["model"],
        json!({"providerId":provider,"modelId":"alpha"}),
        "{sent}"
    );
    assert_eq!(sent, json!({"provider":provider,"modelId":"alpha"}));
    peer.finish().await;
    settled("request forwarder", forward).await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previewed_model_cannot_switch_to_a_namesake_after_disable() {
    let home = temp_dir("dim-acp-disabled-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    let id = profile_for(&mut native, &provider, "alpha").await;
    let mut peer = Peer::connect_as(&server, Some(id)).await;
    peer.initialize().await;
    let preview = peer.ok("session/options", json!({"cwd":cwd})).await;
    let choice =
        json!({"configId":"model","type":"id","value":option(&preview,"model")["currentValue"]});
    let args = json!({"cwd":cwd,"configOptions":[choice,{"configId":"effort","type":"id","value":"high"}]});
    let opened = peer.ok("session/new", args.clone()).await;
    let actual = adopted_model(&mut native, &opened).await;
    assert_eq!(
        actual["model"],
        json!({"providerId":provider,"modelId":"alpha"})
    );
    assert_eq!(actual["modelPreferences"]["reasoningEffort"], "high");
    let other = add_plain_model(&mut native, "alpha").await;
    let view = native
        .rpc("provider.management", json!({"providerId":provider}))
        .await;
    assert_ok(&view);
    assert_ok(
        &native
            .rpc(
                "provider.update",
                json!({"providerId":provider,
        "expectedVersion":view["result"]["providers"][0]["version"],"patch":{"enabled":false}}),
            )
            .await,
    );
    for (method, params) in [
        ("session/options", json!({"cwd":cwd})),
        (
            "session/set_config_option",
            json!({"sessionId":opened["sessionId"],"configId":"model","type":"id","value":choice["value"]}),
        ),
        ("session/new", args),
    ] {
        let error = peer.error(method, params, -32001).await;
        assert_eq!(error["nativeAppError"], "provider_failed");
    }
    let changed = peer
        .ok(
            "session/new",
            json!({"cwd":cwd,"configOptions":[
                {"configId":"model","type":"id","value":format!("{other}/alpha")}
            ]}),
        )
        .await;
    assert_eq!(
        adopted_model(&mut native, &changed).await["model"],
        json!({"providerId":other,"modelId":"alpha"})
    );
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bare_model_ids_are_ignored_on_v2_creation_and_still_selectable_in_v1() {
    let home = temp_dir("dim-acp-bare-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    assert_ok(
        &native
            .rpc(
                "provider.select",
                json!({"cwd":cwd,"providerId":provider,"modelId":"alpha"}),
            )
            .await,
    );
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    for value in ["beta", "missing/beta"] {
        let opened = peer
            .ok(
                "session/new",
                json!({"cwd":cwd,"configOptions":[
                    {"configId":"effort","type":"id","value":"high"},
                    {"configId":"model","type":"id","value":value}
                ]}),
            )
            .await;
        let actual = adopted_model(&mut native, &opened).await;
        assert_eq!(
            actual["model"],
            json!({"providerId":provider,"modelId":"alpha"})
        );
        assert_eq!(actual["modelPreferences"]["reasoningEffort"], "high");
        peer.error(
            "session/set_config_option",
            json!({"sessionId":opened["sessionId"],
            "configId":"model","type":"id","value":value}),
            -32602,
        )
        .await;
    }
    peer.finish().await;
    let mut peer = Peer::connect(&server).await;
    peer.ok(
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    let opened = peer
        .ok("session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await;
    fn v1_model(response: &Value) -> &Value {
        response["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "model")
            .unwrap()
    }
    let models = v1_model(&opened);
    assert_eq!(models["currentValue"], "alpha");
    assert!(
        models["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["value"] == "beta")
    );
    let id = &opened["sessionId"];
    peer.error(
        "session/set_config_option",
        json!({"sessionId":id,"configId":"model","value":format!("{provider}/beta")}),
        -32602,
    )
    .await;
    let changed = peer
        .ok(
            "session/set_config_option",
            json!({"sessionId":id,"configId":"model","value":"beta"}),
        )
        .await;
    assert_eq!(v1_model(&changed)["currentValue"], "beta");
    assert_eq!(
        adopted_model(&mut native, &opened).await["model"],
        json!({"providerId":provider,"modelId":"beta"})
    );
    peer.ok("session/close", json!({"sessionId":id})).await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

async fn managed_model_peer(
    cwd: &std::path::Path,
    providers: &[&str],
) -> (RunningServer, Client, Peer) {
    let row = super::managed_provider::provider_models(&[
        ("acme", "team/fixture-model"),
        ("acme/team", "fixture-model"),
        ("acme%2Fteam", "fixture-model"),
    ]);
    let server = start_configured(
        cwd,
        false,
        ServerConfig {
            managed_provider: Some(row),
            ..Default::default()
        },
    )
    .await;
    let mut native = Client::new_version(&server, false, 3).await;
    for provider in providers {
        assert_ok(
            &native
                .rpc("provider.refresh", json!({"providerId":provider}))
                .await,
        );
    }
    assert_ok(
        &native
            .rpc(
                "provider.select",
                json!({
                    "cwd":cwd,"providerId":"acme/team","modelId":"fixture-model"
                }),
            )
            .await,
    );
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    (server, native, peer)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_model_values_distinguish_slashes_and_literal_percent_escapes() {
    let home = temp_dir("dim-acp-slashes-");
    let cwd = home.path().canonicalize().unwrap();
    let (server, mut native, mut peer) =
        managed_model_peer(&cwd, &["acme", "acme/team", "acme%2Fteam"]).await;
    let preview = peer.ok("session/options", json!({"cwd":cwd})).await;
    let models = option(&preview, "model");
    let rows = models["options"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{models}");
    let session = peer.ok("session/new", json!({"cwd":cwd})).await;
    for (provider, model, expected) in [
        ("acme", "team/fixture-model", "acme/team/fixture-model"),
        ("acme/team", "fixture-model", "acme%2Fteam/fixture-model"),
        (
            "acme%2Fteam",
            "fixture-model",
            "acme%252Fteam/fixture-model",
        ),
    ] {
        let name = format!("Fixture model ({provider})");
        let row = rows
            .iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("{models}"));
        let value = &row["value"];
        let opened = peer
            .ok(
                "session/new",
                json!({"cwd":cwd,"configOptions":[
                    {"configId":"model","type":"id","value":value}
                ]}),
            )
            .await;
        let changed = peer
            .ok(
                "session/set_config_option",
                json!({
                    "sessionId":session["sessionId"],"configId":"model","type":"id","value":value
                }),
            )
            .await;
        let created = adopted_model(&mut native, &opened).await;
        let updated = adopted_model(&mut native, &session).await;
        let target = json!({"providerId":provider,"modelId":model});
        assert_eq!(created["model"], target, "{models} {updated}");
        assert_eq!(updated["model"], target);
        assert_eq!(value, expected);
        assert_eq!(option(&opened, "model")["currentValue"], *value);
        assert_eq!(option(&changed, "model")["currentValue"], *value);
    }
    peer.ok("session/close", json!({"sessionId":session["sessionId"]}))
        .await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_model_values_survive_a_later_catalog_entry() {
    let home = temp_dir("dim-acp-later-");
    let cwd = home.path().canonicalize().unwrap();
    let (server, mut native, mut peer) = managed_model_peer(&cwd, &["acme/team"]).await;
    let preview = peer.ok("session/options", json!({"cwd":cwd})).await;
    let models = option(&preview, "model");
    assert_eq!(models["options"].as_array().unwrap().len(), 1, "{models}");
    let args = json!({"cwd":cwd,"configOptions":[
        {"configId":"model","type":"id","value":models["currentValue"]}
    ]});
    let first = peer.ok("session/new", args.clone()).await;
    let target = json!({"providerId":"acme/team","modelId":"fixture-model"});
    assert_eq!(adopted_model(&mut native, &first).await["model"], target);
    assert_ok(
        &native
            .rpc("provider.refresh", json!({"providerId":"acme"}))
            .await,
    );
    let second = peer.ok("session/new", args).await;
    assert_eq!(adopted_model(&mut native, &second).await["model"], target);
    let current = option(&second, "model");
    assert_eq!(current["options"].as_array().unwrap().len(), 2, "{current}");
    assert_eq!(current["currentValue"], models["currentValue"]);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[path = "acp_v2/admission.rs"]
mod admission;

async fn subagent_server(
    home: &tempfile::TempDir,
    runs: Arc<AtomicUsize>,
    extra: impl FnOnce(&mut AgentBuilder),
) -> (RunningServer, Client, String) {
    let cwd = home.path().canonicalize().unwrap();
    let server = launch_inner_with_model(
        Arc::new(super::collaboration::MemberApprovalTools(runs)),
        Some(Arc::new(super::collaboration::MemberApprovalModel)),
        ServerConfig {
            product_home: Some(home.path().to_owned()),
            target_home: Some(home.path().join("native")),
            idle_unload_after: Duration::from_secs(3600),
            session_defaults: dim_agent_runtime::SessionConfig {
                tools: Some(vec![
                    "agent".into(),
                    "branch".into(),
                    "echo".into(),
                    "wait".into(),
                    "danger".into(),
                    "member_approval_allow".into(),
                    "member_approval_reject".into(),
                ]),
                ..Default::default()
            },
            ..ServerConfig::default()
        },
        dim_app_server::collaboration::install,
        extra,
    )
    .await
    .unwrap();
    let mut native = Client::new_version(&server, false, 3).await;
    let capabilities = dim_agent_types::CatalogCapabilities::with_limits(32000, 128);
    assert_ok(
        &native
            .rpc(
                "provider.create",
                json!({
                    "providerId": "018ec73f-0000-7000-8000-000000000004",
                    "displayName": "Team fixture",
                    "connection": {
                        "driverKind": "openai-compatible",
                        "baseUrl": "http://localhost/v1",
                        "auth": {"type": "anonymous"}
                    },
                    "models": [{
                        "modelId": "alpha",
                        "displayName": "alpha",
                        "status": "active",
                        "capabilities": capabilities
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    assert_ok(
        &native
            .rpc(
                "provider.select",
                json!({
                    "providerId": "018ec73f-0000-7000-8000-000000000004",
                    "modelId": "alpha"
                }),
            )
            .await,
    );
    let created = native
            .rpc(
                "session.create",
                json!({
                    "cwd": cwd,
                    "tools": ["agent", "branch", "echo", "danger", "member_approval_allow", "member_approval_reject"],
                    "permissionPolicy": {"preset": "workspace-write", "allowedTools": ["agent"]}
                }),
            )
            .await;
    assert_ok(&created);
    let lead = created["result"]["sessionId"].as_str().unwrap().to_owned();
    (server, native, lead)
}

fn approval_assignment() -> String {
    format!(
        "tool:agent {}",
        json!({
            "action": "request",
            "title": "Verifier",
            "profile": {
                "name": "approval-worker",
                "description": "approval fixture",
                "systemPrompt": "work",
                "tools": ["agent", "danger"]
            },
            "prompt": "tool:danger {\"command\":\"cargo test\"}"
        })
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acp_v2_child_cancel_withdraws_permission_and_reports_the_result() {
    let home = temp_dir("dim-acp-cancel-");
    let cwd = home.path().canonicalize().unwrap();
    let runs = Arc::new(AtomicUsize::new(0));
    let (server, native, lead) = subagent_server(&home, runs.clone(), |_| {}).await;
    drop(native);
    let mut peer = Peer::observe_files(&server, &lead, &cwd).await;
    let prompt = peer
        .send(
            "session/prompt",
            json!({
                "sessionId": lead, "prompt":[{"type":"text","text":approval_assignment()}]
            }),
        )
        .await;
    let mut child = None;
    let mut permission = None;
    while child.is_none() || permission.is_none() {
        let frame = peer.read().await;
        let update = &frame["params"]["update"];
        if frame["method"] == "session/request_permission" {
            permission = Some(frame);
        } else if update["sessionUpdate"] == "subagent_update"
            && update["state"]["state"] == "running"
        {
            assert_eq!(update["capabilities"], json!({"cancel":{}}));
            child = Some(update["sessionId"].clone());
        } else if frame["id"] == prompt {
            assert!(frame["result"]["messageId"].is_string(), "{frame}");
        }
    }
    let child = child.unwrap();
    let permission = permission.unwrap();
    assert_eq!(permission["params"]["sessionId"], child);
    peer.notify("session/cancel", json!({"sessionId":child}))
        .await;
    let mut withdrawn = false;
    let mut idle = false;
    let mut mirrored = false;
    let mut reported = false;
    let mut cleared = false;
    while !(withdrawn && idle && mirrored && cleared) {
        let frame = peer.read().await;
        let session = &frame["params"]["sessionId"];
        let update = &frame["params"]["update"];
        if frame["method"] == "$/cancel_request" {
            assert_eq!(frame["params"]["requestId"], permission["id"]);
            withdrawn = true;
        } else if session == &child && update["state"] == "idle" {
            assert_eq!(update["stopReason"], "cancelled", "{frame}");
            idle = true;
        } else if update["sessionId"] == child && update["state"]["state"] == "idle" {
            assert_eq!(session, &lead);
            assert_eq!(update["state"]["stopReason"], "cancelled", "{frame}");
            assert_eq!(update["capabilities"], json!({}));
            mirrored = true;
        } else if session == &lead && update["sessionUpdate"] == "agent_message_chunk" {
            reported |= update["content"]["text"]
                .as_str()
                .is_some_and(|text| text.contains("Status: cancelled"));
        } else if session == &lead
            && reported
            && update["state"] == "idle"
            && update["background"] == json!([])
        {
            cleared = true;
        }
    }
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acp_v2_subagent_delegates_approves_completes_and_replays() {
    tokio::time::timeout(FLOW_GUARD, async {
        let home = temp_dir("dim-acp-subagent-");
        let cwd = home.path().canonicalize().unwrap();
        let runs = Arc::new(AtomicUsize::new(0));
        let (server, native, lead) = subagent_server(&home, runs.clone(), |_| {}).await;
        drop(native);

        let mut peer = Peer::connect(&server).await;
        peer.initialize().await;
        peer.ok("session/resume", json!({"sessionId": lead, "cwd": cwd}))
            .await;
        peer.updates.clear();

        let prompt_text = approval_assignment();
        let prompt_id = peer
            .send(
                "session/prompt",
                json!({
                    "sessionId": lead,
                    "prompt": [{"type": "text", "text": prompt_text}]
                }),
            )
            .await;

        let mut child_id: Option<String> = None;
        let mut task = false;
        let mut completed = false;
        let mut saw_child_running = false;
        let mut saw_background = false;
        let mut saw_permission = false;
        let mut saw_child_idle = false;
        let mut saw_parent_idle_mirror = false;
        let mut saw_report = false;
        let mut saw_final_idle = false;
        let mut prompt_answered = false;

        while !(prompt_answered
            && saw_permission
            && saw_child_idle
            && saw_parent_idle_mirror
            && saw_report
            && saw_final_idle)
        {
            let frame = peer.read().await;
            if frame["id"] == prompt_id {
                assert!(frame["result"]["messageId"].is_string(), "{frame}");
                prompt_answered = true;
                continue;
            }
            if frame["method"] == "session/request_permission" {
                let expected = child_id
                    .as_deref()
                    .expect("subagent must be announced before permission request");
                assert_eq!(frame["params"]["sessionId"], expected, "{frame}");
                assert!(frame["params"].get("subject").is_none(), "{frame}");
                saw_permission = true;
                let reply = json!({
                    "jsonrpc": "2.0",
                    "id": frame["id"],
                    "result": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}
                });
                peer.stream
                    .get_mut()
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
                continue;
            }
            assert_eq!(frame["method"], "session/update", "{frame}");
            let session = frame["params"]["sessionId"].as_str().unwrap();
            let update = &frame["params"]["update"];
            match update["sessionUpdate"].as_str().unwrap() {
                "session_message" if Some(session) == child_id.as_deref() => {
                    assert_eq!(update["senderSessionId"], lead);
                    assert!(
                        update["content"][0]["text"]
                            .as_str()
                            .unwrap()
                            .contains("tool:danger")
                    );
                    task = true;
                }
                "tool_call_update"
                    if Some(session) == child_id.as_deref() && update["status"] == "completed" =>
                {
                    assert!(task && !saw_child_idle);
                    completed = true;
                }
                "subagent_update" => {
                    assert_eq!(session, lead, "{frame}");
                    match update["state"]["state"].as_str() {
                        Some("running") => assert_eq!(update["capabilities"], json!({"cancel":{}})),
                        Some("idle") => assert_eq!(update["capabilities"], json!({})),
                        _ if update.get("capabilities").is_some() => {
                            assert!(saw_child_running);
                            assert_eq!(update["capabilities"], json!({}));
                        }
                        _ => {}
                    }
                    let announced = update["sessionId"].as_str().unwrap().to_owned();
                    if let Some(existing) = &child_id {
                        assert_eq!(existing, &announced);
                    } else {
                        assert_eq!(update["title"], "Verifier", "{frame}");
                        child_id = Some(announced);
                    }
                    if update["state"]["state"] == "idle" {
                        assert_eq!(update["state"]["stopReason"], "end_turn", "{frame}");
                        saw_parent_idle_mirror = true;
                    }
                }
                "agent_message_chunk" => {
                    if session == lead
                        && update["content"]["text"]
                            .as_str()
                            .is_some_and(|text| text.contains("Action executed"))
                    {
                        saw_report = true;
                    }
                }
                "state_update" => {
                    if Some(session) == child_id.as_deref() {
                        if update["state"] == "running" {
                            saw_child_running = true;
                        } else if update["state"] == "idle" {
                            assert_eq!(update["stopReason"], "end_turn", "{frame}");
                            saw_child_idle = true;
                        }
                    } else if session == lead {
                        let bg = update["background"].as_array().unwrap();
                        if child_id.as_deref().is_some_and(|cid| {
                            bg.iter()
                                .any(|item| item["type"] == "subagent" && item["sessionId"] == cid)
                        }) {
                            saw_background = true;
                        } else if saw_report && update["state"] == "idle" && bg.is_empty() {
                            saw_final_idle = true;
                        }
                    }
                }
                _ => {}
            }
        }
        assert!(task && completed);
        assert!(saw_child_running);
        assert!(saw_background);
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        let child = child_id.unwrap();
        peer.error(
            "session/prompt",
            json!({"sessionId": child, "prompt": [{"type": "text", "text": "no"}]}),
            -32602,
        )
        .await;
        peer.error("session/close", json!({"sessionId": child}), -32602)
            .await;
        let member = json!({"sessionId":child,"cwd":cwd});
        for method in ["session/options", "session/resume"] {
            peer.error(method, member.clone(), -32602).await;
        }
        peer.finish().await;

        let mut peer2 = Peer::connect(&server).await;
        peer2.initialize().await;
        for method in ["session/options", "session/resume"] {
            peer2.error(method, member.clone(), -32602).await;
        }
        assert!(peer2.updates.is_empty());
        let resume_id = peer2
            .send(
                "session/resume",
                json!({"sessionId": lead, "cwd": cwd, "replayFrom": {"type": "start"}}),
            )
            .await;
        let mut replayed = Vec::new();
        let mut answered = false;
        let mut mirrored = false;
        while !answered || !mirrored {
            let frame = peer2.read().await;
            if frame["id"] == resume_id {
                assert!(frame["result"].is_object(), "{frame}");
                answered = true;
                continue;
            }
            assert_eq!(frame["method"], "session/update", "{frame}");
            if frame["params"]["update"]["sessionUpdate"] == "replay_complete" {
                assert!(!answered);
            }
            mirrored |= frame["params"]["update"]["sessionId"] == child
                && frame["params"]["update"]["state"]["state"] == "idle";
            replayed.push((
                frame["params"]["sessionId"].as_str().unwrap().to_owned(),
                frame["params"]["update"].clone(),
            ));
        }

        let root_marker = replayed
            .iter()
            .position(|(s, u)| s == &lead && u["sessionUpdate"] == "replay_complete")
            .expect("root replay_complete");
        let child_marker = replayed
            .iter()
            .position(|(s, u)| s == &child && u["sessionUpdate"] == "replay_complete")
            .expect("child replay_complete");
        let announce = replayed
            .iter()
            .position(|(s, u)| {
                s == &lead
                    && u["sessionUpdate"] == "subagent_update"
                    && u["sessionId"] == child
                    && u.get("state").is_none()
            })
            .expect("replayed subagent announcement");
        let child_state = replayed
            .iter()
            .position(|(s, u)| {
                s == &child
                    && u["sessionUpdate"] == "state_update"
                    && u["state"] == "idle"
                    && u["stopReason"] == "end_turn"
            })
            .expect("current child idle state");
        let mirror_state = replayed
            .iter()
            .position(|(s, u)| {
                s == &lead
                    && u["sessionUpdate"] == "subagent_update"
                    && u["sessionId"] == child
                    && u["state"]["state"] == "idle"
                    && u["state"]["stopReason"] == "end_turn"
            })
            .expect("current parent mirror state");
        assert!(announce < root_marker);
        assert!(announce < child_marker);
        let body = &replayed[announce + 1..child_marker];
        assert!(
            body.iter()
                .any(|(id, u)| id == &child && u["sessionUpdate"] == "session_message")
        );
        assert!(body.iter().any(|(id, u)| id == &child
            && u["sessionUpdate"] == "tool_call_update"
            && u["status"] == "completed"));
        assert!(child_marker < child_state);
        assert!(root_marker < mirror_state);
        assert!(
            !replayed[..child_marker]
                .iter()
                .any(|(s, u)| s == &child && u["sessionUpdate"] == "state_update")
        );
        assert_eq!(replayed[announce].1["title"], "Verifier");
        peer2.finish().await;

        let mut native = Client::new_version(&server, false, 3).await;
        assert_ok(
            &native
                .rpc("session.attach", json!({"sessionId": lead}))
                .await,
        );
        let branches = native
            .rpc("session.branches", json!({"sessionId": lead}))
            .await;
        assert_ok(&branches);
        let branch_point = branches["result"]["branches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["branchId"] == "main")
            .unwrap()["head"]
            .as_u64()
            .unwrap();

        let off_branch_prompt = format!(
            "tool:agent {}",
            json!({
                "action": "request",
                "title": "OffBranch",
                "profile": {
                    "name": "off-branch-worker",
                    "description": "off-branch fixture",
                    "systemPrompt": "work",
                    "tools": ["agent", "danger"]
                },
                "prompt": "tool:danger {\"command\":\"cargo check\"}"
            })
        );
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": lead,
                        "branchId": "main",
                        "text": off_branch_prompt,
                        "mode": "queue"
                    }),
                )
                .await,
        );
        let approval = native.notice("approval.request").await;
        let approval_req_id = approval["params"]["requestId"].as_str().unwrap().to_owned();

        let created_branch = native
            .rpc(
                "session.branch_create",
                json!({
                    "sessionId": lead,
                    "parentBranchId": "main",
                    "at": branch_point,
                    "prompt": "sibling"
                }),
            )
            .await;
        assert_ok(&created_branch);
        let sibling = created_branch["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ok(
            &native
                .rpc(
                    "session.idle",
                    json!({"sessionId": lead, "branchId": sibling}),
                )
                .await,
        );
        assert_ok(
            &native
                .rpc(
                    "session.branch_set_default",
                    json!({"sessionId": lead, "branchId": sibling}),
                )
                .await,
        );

        let mut peer3 = Peer::connect(&server).await;
        peer3.initialize().await;
        let fresh_resume_id = peer3
            .send(
                "session/resume",
                json!({"sessionId": lead, "cwd": cwd, "replayFrom": {"type": "start"}}),
            )
            .await;
        let mut fresh_frames = Vec::new();
        loop {
            let frame = peer3.read().await;
            if frame["id"] == fresh_resume_id {
                assert!(frame["result"].is_object(), "{frame}");
                break;
            }
            assert_eq!(frame["method"], "session/update", "{frame}");
            fresh_frames.push((
                frame["params"]["sessionId"].as_str().unwrap().to_owned(),
                frame["params"]["update"].clone(),
            ));
        }
        let off_announce = fresh_frames
            .iter()
            .position(|(s, u)| {
                s == &lead
                    && u["sessionUpdate"] == "subagent_update"
                    && u["title"] == "OffBranch"
                    && u.get("state").is_none()
            })
            .expect("fresh connection must announce off-branch subagent");
        let off_child = fresh_frames[off_announce].1["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(off_child, child);
        assert!(
            fresh_frames
                .iter()
                .any(|(id, u)| id == &child && u["sessionUpdate"] == "session_message")
        );
        let off_marker = fresh_frames
            .iter()
            .position(|(s, u)| s == &off_child && u["sessionUpdate"] == "replay_complete")
            .expect("fresh connection must send replay_complete for off-branch subagent");
        let off_unknown = fresh_frames
            .iter()
            .position(|(s, u)| {
                s == &off_child && u["sessionUpdate"] == "state_update" && u["state"] == "unknown"
            })
            .expect("fresh connection must report off-branch subagent as unknown");
        assert!(off_announce < off_marker && off_marker < off_unknown);
        let off_mirror = fresh_frames
            .iter()
            .position(|(id, u)| {
                id == &lead && u["sessionId"] == off_child && u["state"]["state"] == "unknown"
            })
            .expect("the parent must mirror the off-branch state");
        let off_offer = fresh_frames
            .iter()
            .position(|(id, u)| {
                id == &lead && u["sessionId"] == off_child && u.get("capabilities").is_some()
            })
            .expect("the pending assignment must become cancellable after replay");
        assert!(off_unknown < off_mirror && off_mirror < off_offer);
        assert_eq!(
            fresh_frames[off_offer].1["capabilities"],
            json!({"cancel":{}})
        );
        assert!(fresh_frames[off_offer].1.get("state").is_none());
        assert!(
            fresh_frames[off_announce + 1..off_marker]
                .iter()
                .any(|(id, u)| id == &off_child && u["sessionUpdate"] == "session_message")
        );
        let last_fresh_root = fresh_frames
            .iter()
            .rev()
            .find(|(s, u)| s == &lead && u["sessionUpdate"] == "state_update")
            .expect("fresh connection root state_update");
        assert!(
            last_fresh_root.1["background"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "subagent" && item["sessionId"] == off_child),
            "off-branch subagent missing from fresh connection background: {last_fresh_root:?}"
        );

        assert_ok(
            &native
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": lead,
                        "branchId": "main",
                        "requestId": approval_req_id,
                        "decision": "allow"
                    }),
                )
                .await,
        );

        let mut saw_off_idle = false;
        let mut saw_off_mirror = false;
        let mut saw_off_bg_cleared = false;
        while !(saw_off_idle && saw_off_mirror && saw_off_bg_cleared) {
            let frame = peer3.read().await;
            if frame["method"] != "session/update" {
                continue;
            }
            let session = frame["params"]["sessionId"].as_str().unwrap();
            let update = &frame["params"]["update"];
            match update["sessionUpdate"].as_str().unwrap() {
                "state_update" if session == off_child && update["state"] == "idle" => {
                    assert_eq!(update["stopReason"], "end_turn", "{frame}");
                    assert!(
                        saw_off_bg_cleared,
                        "parent background must settle independently"
                    );
                    saw_off_idle = true;
                }
                "subagent_update"
                    if session == lead
                        && update["sessionId"] == off_child
                        && update["state"]["state"] == "idle" =>
                {
                    assert_eq!(update["state"]["stopReason"], "end_turn", "{frame}");
                    saw_off_mirror = true;
                }
                "state_update" if session == lead => {
                    let bg = update["background"].as_array().unwrap();
                    if !bg
                        .iter()
                        .any(|item| item["type"] == "subagent" && item["sessionId"] == off_child)
                    {
                        saw_off_bg_cleared = true;
                    }
                }
                _ => {}
            }
        }
        assert_ok(
            &native
                .rpc(
                    "session.idle",
                    json!({"sessionId": lead, "branchId": "main"}),
                )
                .await,
        );
        drop(native);
        assert_eq!(runs.load(Ordering::SeqCst), 2);

        peer3.finish().await;
        server.shutdown();
        server.join().await.unwrap();
    })
    .await
    .expect("real app-server subagent flow finished in time");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_route_recovery_skips_write_for_disabled_target_provider() {
    let home = temp_dir("acp-rebind-disabled-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let p = reasoning_provider(&mut native, BASE).await;
    let p2 = reasoning_provider(&mut native, BASE).await;
    let route =
        json!({"providerId":p,"connection":{"apiFormat":"openai-compatible","baseUrl":ROUTE}});
    assert_ok(&native.rpc("provider.routes.set", route).await);
    let created = native
        .rpc(
            "session.create",
            json!({"cwd":cwd,"model":{"provider":p,"modelId":"beta"}}),
        )
        .await;
    assert_ok(&created);
    let sid = &created["result"]["sessionId"];
    drop(native);
    server.shutdown();
    server.join().await.unwrap();

    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let no_model = peer
        .error("session/resume", json!({"sessionId":sid,"cwd":cwd}), -32001)
        .await;
    assert_eq!(no_model["nativeAppError"], "provider_route_unavailable");
    peer.ok("providers/disable", json!({"providerId":p2})).await;
    let before = adopted_model(&mut native, &created["result"]).await;
    let failed = peer
        .error(
            "session/resume",
            json!({
                "sessionId":sid,
                "cwd":cwd,
                "configOptions":[{"configId":"model","type":"id","value":format!("{p2}/alpha")}]
            }),
            -32001,
        )
        .await;
    let after = adopted_model(&mut native, &created["result"]).await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(before["catalogProviderId"], p);
    assert_eq!(before["model"]["modelId"], "beta");
    assert_eq!(after["model"], before["model"]);
    assert_eq!(failed["nativeAppError"], "provider_route_unavailable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_failure_after_creation_reports_new_session_id() {
    let home = temp_dir("acp-fork-failure-id-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let p = reasoning_provider(&mut native, BASE).await;
    let p2 = reasoning_provider(&mut native, BASE).await;
    let created = native
        .rpc(
            "session.create",
            json!({"cwd":cwd,"model":{"provider":p,"modelId":"beta"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();

    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    peer.ok("providers/disable", json!({"providerId":p2})).await;
    let error = peer
        .error(
            "session/fork",
            json!({
                "sessionId":sid,
                "cwd":cwd,
                "configOptions":[{"configId":"model","type":"id","value":format!("{p2}/alpha")}]
            }),
            -32001,
        )
        .await;
    let listed = peer.ok("session/list", json!({"cwd":cwd})).await;
    let source = adopted_model(&mut native, &created["result"]).await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();

    assert_eq!(error["nativeAppError"], "provider_route_disabled");
    let created_id = error["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("missing sessionId in {error}"));
    assert_ne!(created_id, sid);
    assert!(
        listed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["sessionId"] == created_id),
        "created {created_id} not in {listed}"
    );
    assert_eq!(source["model"]["modelId"], "beta");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_reconciles_model_change_during_mcp_bind_on_real_server() {
    use axum::{
        Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::post,
    };
    use std::sync::Arc;
    use tokio::sync::Notify;

    #[derive(Default)]
    struct Gate {
        entered: Notify,
        release: Notify,
    }

    async fn mcp_rpc(State(gate): State<Arc<Gate>>, Json(body): Json<Value>) -> impl IntoResponse {
        let Some(id) = body.get("id").cloned() else {
            return StatusCode::ACCEPTED.into_response();
        };
        let result = match body["method"].as_str().unwrap_or_default() {
            "initialize" => {
                gate.entered.notify_one();
                gate.release.notified().await;
                json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "hold", "version": "1"}
                })
            }
            "tools/list" => json!({"tools": []}),
            _ => json!({}),
        };
        Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
    }

    let gate = Arc::new(Gate::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mcp_url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    let mcp_server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/mcp", post(mcp_rpc))
                .with_state(gate.clone()),
        )
        .with_graceful_shutdown(stop.clone().cancelled_owned())
        .into_future(),
    );

    let home = temp_dir("acp-fork-mcp-race-");
    let cwd = home.path().canonicalize().unwrap();
    let server = start_configured(&cwd, true, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let p = reasoning_provider(&mut native, BASE).await;
    let p2 = reasoning_provider(&mut native, BASE).await;
    let created = native
        .rpc(
            "session.create",
            json!({"cwd":cwd,"model":{"provider":p,"modelId":"beta"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let req = peer
        .send(
            "session/fork",
            json!({
                "sessionId": sid,
                "cwd": cwd,
                "mcpServers": [{"type": "http", "name": "hold", "url": mcp_url, "headers": []}]
            }),
        )
        .await;

    settled("mcp bind entered", gate.entered.notified()).await;
    let listed = native.rpc("session.summaries", json!({})).await;
    assert_ok(&listed);
    let fork_id = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["sessionId"].as_str().unwrap())
        .find(|id| *id != sid)
        .unwrap()
        .to_owned();
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId": fork_id}))
            .await,
    );
    assert_ok(
        &native
            .rpc(
                "session.model.update",
                json!({
                    "sessionId": fork_id,
                    "branchId": "main",
                    "providerId": p2,
                    "modelId": "alpha"
                }),
            )
            .await,
    );
    loop {
        let notice = native.notice("session.event").await;
        if notice["params"]["sessionId"] == fork_id
            && notice["params"]["event"]["type"] == "context"
            && notice["params"]["event"]["name"] == "configured"
        {
            break;
        }
    }
    assert_ok(
        &native
            .rpc(
                "session.rename",
                json!({"sessionId": fork_id, "title": "Renamed during MCP bind"}),
            )
            .await,
    );
    peer.ok("session/list", json!({"cwd": cwd})).await;
    gate.release.notify_one();

    let response = peer.reply(req).await;
    assert_eq!(response["result"]["sessionId"], fork_id, "{response}");
    assert_eq!(
        option(&response["result"], "model")["currentValue"],
        format!("{p}/beta"),
        "{response}"
    );
    let target = format!("{p2}/alpha");
    settled(
        "config_option_update after fork catch-up",
        peer.wait_update(|u| {
            u["sessionUpdate"] == "config_option_update"
                && u["configOptions"].as_array().is_some_and(|opts| {
                    opts.iter()
                        .any(|o| o["configId"] == "model" && o["currentValue"] == target)
                })
        }),
    )
    .await;
    settled(
        "session_info_update after fork catch-up",
        peer.wait_update(|u| {
            u["sessionUpdate"] == "session_info_update" && u["title"] == "Renamed during MCP bind"
        }),
    )
    .await;

    peer.ok("session/list", json!({"cwd": cwd})).await;
    assert_eq!(peer.config_updates(), 1, "{:?}", peer.updates);
    peer.finish().await;
    stop.cancel();
    let _ = mcp_server.await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_accepts_archived_source_session_on_real_server() {
    let home = temp_dir("acp-fork-archived-");
    let cwd = home.path().canonicalize().unwrap();
    let other_dir = temp_dir("acp-fork-archived-other-");
    let other_cwd = other_dir.path().canonicalize().unwrap();
    let server = start_configured(&cwd, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let p = reasoning_provider(&mut native, BASE).await;
    let created = native
        .rpc(
            "session.create",
            json!({"cwd": cwd, "model": {"provider": p, "modelId": "beta"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let archived = native
        .rpc("session.archive", json!({"sessionId": sid}))
        .await;
    assert_ok(&archived);
    assert!(archived["result"]["archivedAt"].as_u64().is_some());

    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let listed = peer.ok("session/list", json!({"cwd": cwd})).await;
    assert_eq!(listed["sessions"], json!([]), "{listed}");

    let mut v1 = Peer::connect(&server).await;
    v1.ok(
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    v1.error(
        "session/fork",
        json!({"sessionId":sid,"cwd":other_cwd,"mcpServers":[]}),
        -32602,
    )
    .await;
    v1.finish().await;
    let moved = peer
        .ok("session/fork", json!({"sessionId":sid,"cwd":other_cwd}))
        .await;
    assert_ne!(moved["sessionId"], sid);
    let listed = peer.ok("session/list", json!({"cwd":other_cwd})).await;
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(listed["sessions"][0]["sessionId"], moved["sessionId"]);
    assert_eq!(listed["sessions"][0]["cwd"], json!(other_cwd));

    let preview = peer
        .ok("session/options", json!({"sessionId":sid,"cwd":cwd}))
        .await;
    assert_eq!(
        option(&preview, "model")["currentValue"],
        format!("{p}/beta")
    );
    let forked = peer
        .ok("session/fork", json!({"sessionId": sid, "cwd": cwd}))
        .await;
    let fork_id = forked["sessionId"].as_str().unwrap();
    assert_ne!(fork_id, sid);
    assert_eq!(
        option(&forked, "model")["currentValue"],
        format!("{p}/beta"),
        "{forked}"
    );
    peer.ok("session/list", json!({"cwd": cwd})).await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_declared_extensions_deliver_current_title_goal_and_usage_across_reconnect() {
    use axum::{
        Json, Router,
        response::sse::{Event, Sse},
        routing::post,
    };
    use dim_agent_capabilities::{
        context::{model::ProductContextModel, summary_strategy::ProductSummaryStrategyConfig},
        defaults::adapters::DefaultPrepareModelPlugin,
        history::HistoryRenderer,
        host::{IdentityContext, PrepareContextHost},
        model_provider::ModelProviderPlugin,
        permission::PermissionRules,
    };
    use std::os::unix::fs::PermissionsExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            let chunk = json!({
                "id": "ext-1",
                "object": "chat.completion.chunk",
                "created": 0,
                "model": body["model"],
                "choices": [{
                    "index": 0,
                    "delta": {"content": "ready"},
                    "finish_reason": "stop"
                }]
            });
            Sse::new(futures_util::stream::iter(vec![Ok::<
                Event,
                std::convert::Infallible,
            >(
                Event::default().data(chunk.to_string()),
            )]))
        }),
    );
    let mock_server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let store = super::deletion::Store::new();
    let home = store.0.join("home");
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_session_title::install(&mut builder);
    dim_goal::install(&mut builder);
    defaults::install_with_prompt_capability(&mut builder, ModelProviderPlugin::process);
    builder
        .require_part(dim_goal::SESSION_PART)
        .require_part(dim_goal::BRANCH_PART)
        .session_value(Arc::new(PermissionRules::empty()))
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        );
    dim_agent_capabilities::prompt::sources::install_empty(&mut builder);
    defaults::install_compaction(
        &mut builder,
        Arc::new(ProductContextModel),
        ProductSummaryStrategyConfig::default(),
    );
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    let socket_dir = tempfile::Builder::new()
        .prefix("dim-acp-ext-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.path().join("server.sock")),
            product_home: Some(home),
            idle_unload_after: Duration::from_secs(3600),
            ..store.config()
        },
    )
    .await
    .unwrap();

    let mut native = Client::new_version(&server, false, 3).await;
    let capabilities = dim_agent_types::CatalogCapabilities::with_limits(16_000, 1_000);
    assert_ok(
        &native
            .rpc(
                "provider.create",
                json!({
                    "providerId": "018ec73f-0000-7000-8000-000000000004",
                    "displayName": "Fixture",
                    "connection": {
                        "driverKind": "openai-compatible",
                        "baseUrl": format!("http://{mock_addr}/v1"),
                        "auth": {"type": "anonymous"}
                    },
                    "models": [{
                        "modelId": "echo",
                        "displayName": "Echo",
                        "status": "active",
                        "capabilities": capabilities
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    assert_ok(
        &native
            .rpc(
                "provider.select",
                json!({"providerId": "018ec73f-0000-7000-8000-000000000004", "modelId": "echo"}),
            )
            .await,
    );

    let caps = json!({
        "_meta": {
            "ai.lody/session_title": {"version": 1},
            "ai.lody/goal": {"version": 1},
            "ai.lody/fork_at_turn": {"version": 1},
            "ai.lody/usage": {"version": 1}
        }
    });
    let mut peer = Peer::connect(&server).await;
    let init = peer
        .ok(
            "initialize",
            json!({"protocolVersion": 2, "info": {"name": "test", "version": "1"}, "capabilities": caps}),
        )
        .await;
    assert_eq!(init["protocolVersion"], 2, "{init}");
    assert_eq!(
        init["capabilities"]["_meta"]["ai.lody/goal"],
        json!({
            "version": 1,
            "actions": ["set", "pause", "resume", "clear"],
            "controlActions": ["pause", "clear"],
            "promptActions": ["set", "pause", "resume", "clear"],
        })
    );
    assert_eq!(
        init["capabilities"]["_meta"]["ai.lody/fork_at_turn"],
        json!({"version": 1})
    );
    assert!(init["capabilities"]["_meta"].get("lody").is_none());

    let opened = peer.ok("session/new", json!({"cwd": store.0})).await;
    let id = opened["sessionId"].as_str().unwrap().to_owned();

    peer.ok(
        "session/prompt",
        json!({"sessionId": id, "prompt": [{"type": "text", "text": "hello"}]}),
    )
    .await;
    peer.wait_update(|u| u["sessionUpdate"] == "state_update" && u["stopReason"] == "end_turn")
        .await;
    peer.wait_update(|u| {
        u["sessionUpdate"] == "usage_update"
            && u["size"] == 16_000
            && u["used"].as_u64().is_some_and(|used| used > 0)
    })
    .await;
    let live_used = peer
        .updates
        .iter()
        .rev()
        .find(|u| u["sessionUpdate"] == "usage_update")
        .unwrap()["used"]
        .as_u64()
        .unwrap();

    peer.ok(
        "session/set_title",
        json!({"sessionId": id, "title": "Tracked Title"}),
    )
    .await;
    peer.wait_update(|u| {
        u["sessionUpdate"] == "session_info_update"
            && u["title"] == "Tracked Title"
            && u["_meta"]["ai.lody/title_source"] == "explicit"
    })
    .await;

    assert_ok(
        &native
            .rpc(
                "session.goal.set",
                json!({"sessionId": id, "branchId": "main", "objective": "Keep current state"}),
            )
            .await,
    );
    peer.wait_update(|u| {
        u["sessionUpdate"] == "session_info_update"
            && u.get("title").is_none()
            && u["_meta"]["ai.lody/goal"]["objective"] == "Keep current state"
    })
    .await;
    assert_ok(
        &native
            .rpc(
                "session.goal.pause",
                json!({"sessionId": id, "branchId": "main"}),
            )
            .await,
    );
    assert_ok(
        &native
            .rpc("session.idle", json!({"sessionId": id, "branchId": "main"}))
            .await,
    );
    peer.wait_update(|u| {
        u["sessionUpdate"] == "session_info_update"
            && u.get("title").is_none()
            && u["_meta"]["ai.lody/goal"]["objective"] == "Keep current state"
            && u["_meta"]["ai.lody/goal"]["status"] == "paused"
    })
    .await;
    peer.ok("session/list", json!({})).await;
    peer.finish().await;

    let mut resumed = Peer::connect(&server).await;
    resumed
        .ok(
            "initialize",
            json!({"protocolVersion": 2, "info": {"name": "test", "version": "1"}, "capabilities": caps}),
        )
        .await;
    let reply = resumed
        .ok(
            "session/resume",
            json!({"sessionId": id, "cwd": store.0, "replayFrom": {"type": "start"}}),
        )
        .await;
    assert!(reply.is_object(), "{reply}");

    let marker = resumed
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "replay_complete")
        .expect("replay_complete received before resume reply");
    for u in &resumed.updates[..marker] {
        assert_ne!(u["sessionUpdate"], "session_info_update", "early info: {u}");
        assert_ne!(u["sessionUpdate"], "usage_update", "early usage: {u}");
    }
    let after = &resumed.updates[marker + 1..];
    let title_updates: Vec<_> = after
        .iter()
        .filter(|u| u["sessionUpdate"] == "session_info_update" && u.get("title").is_some())
        .collect();
    assert_eq!(title_updates.len(), 1, "{after:?}");
    assert_eq!(title_updates[0]["title"], "Tracked Title");
    assert_eq!(
        title_updates[0]["_meta"]["ai.lody/title_source"],
        "explicit"
    );

    let goal_updates: Vec<_> = after
        .iter()
        .filter(|u| {
            u["sessionUpdate"] == "session_info_update" && u["_meta"].get("ai.lody/goal").is_some()
        })
        .collect();
    assert_eq!(goal_updates.len(), 1, "{after:?}");
    assert!(goal_updates[0].get("title").is_none());
    assert_eq!(
        goal_updates[0]["_meta"]["ai.lody/goal"]["objective"],
        "Keep current state"
    );
    assert_eq!(goal_updates[0]["_meta"]["ai.lody/goal"]["status"], "paused");

    resumed
        .wait_update(|u| {
            u["sessionUpdate"] == "usage_update"
                && u["size"] == 16_000
                && u["used"].as_u64().is_some_and(|used| used >= live_used)
        })
        .await;

    resumed.finish().await;
    server.shutdown();
    server.join().await.unwrap();
    mock_server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_unmatched_permission_stays_out_of_history_and_load() {
    use dim_agent_capabilities::permission::approval::{Approval, PromptRequest};
    use dim_agent_types::{ApprovalCallData, ApprovalSource};

    let store = super::deletion::Store::new();
    let server = launch_inner_with_model(
        Arc::new(MockTools),
        None,
        store.config(),
        dim_app_server::collaboration::install,
        |_| {},
    )
    .await
    .unwrap();
    let mut native = Client::new_version(&server, false, 3).await;
    let created = native.rpc("session.create", json!({"cwd":store.0})).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let target = json!({"sessionId":id,"branchId":"main"});
    assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
    let session = server.agent().unwrap().get_session(id).unwrap();
    let approval = session.line("main").unwrap().service::<Approval>().unwrap();
    let prompt = tokio::spawn(async move {
        approval
            .prompt(
                PromptRequest {
                    source: ApprovalSource::Tool {
                        turn_id: "t1".into(),
                        request_id: "synthetic".into(),
                        call_id: "invented".into(),
                    },
                    call: ApprovalCallData {
                        name: "phantom".into(),
                        input: Default::default(),
                    },
                    reason: "confirm".into(),
                    risk: None,
                    env: None,
                },
                Arc::new(|| Box::pin(std::future::pending())),
            )
            .await
    });
    let request = native.notice("approval.request").await;
    assert_eq!(request["params"]["source"]["call_id"], "invented");
    let mut answer = target.clone();
    answer["requestId"] = request["params"]["requestId"].clone();
    answer["decision"] = json!("allow");
    assert_ok(&native.rpc("approval.respond", answer).await);
    prompt.await.unwrap().unwrap();
    let history = native.rpc("session.history", target).await;
    assert_ok(&history);
    let events = history["result"]["events"].as_array().unwrap();
    assert!(
        events.iter().all(|event| event["type"] != "approval"
            && !(event["type"] == "step" && event["name"] == "tool-call")),
        "{events:?}"
    );
    let (mut peer, _) = tool_live::mount_gateway(server.unix_path.as_ref().unwrap(), false).await;
    peer.ok(
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    peer.ok(
        "session/load",
        json!({"sessionId":id,"cwd":store.0,"mcpServers":[]}),
    )
    .await;
    assert!(
        peer.updates
            .iter()
            .all(|u| u["sessionUpdate"] != "tool_call" && u["sessionUpdate"] != "tool_call_update")
    );
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

pub(super) async fn directory_peer(server: &RunningServer, v2: bool) -> Peer {
    let mut peer = Peer::connect(server).await;
    let session = if v2 {
        peer.initialize().await["capabilities"]["session"].clone()
    } else {
        peer.ok(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await["agentCapabilities"]["sessionCapabilities"]
            .clone()
    };
    assert_eq!(session["additionalDirectories"], json!({}), "{session}");
    peer
}

pub(super) async fn directories(server: &RunningServer, id: &str) -> Vec<std::path::PathBuf> {
    use dim_agent_capabilities::permission::session_grants::SessionGrants;
    server
        .agent()
        .unwrap()
        .get_session(id)
        .unwrap()
        .session_service::<SessionGrants>()
        .unwrap()
        .additional_directories()
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn additional_directories_replace_atomically_on_both_protocols() {
    for v2 in [false, true] {
        let home = private_temp_dir("dirs-");
        let root = home.path().canonicalize().unwrap();
        let cwd = root.join("work");
        let first = root.join("first");
        let next = root.join("next");
        let protected = root.join("home/.ssh");
        for dir in [&cwd, &first, &next, &protected] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let (server, mut native) = super::session_grants::directory_server(&root).await;
        let mut peer = directory_peer(&server, v2).await;
        let base = json!({"cwd":cwd,"mcpServers":[]});
        let mut params = base.clone();
        let file = root.join("file");
        std::fs::write(&file, "text").unwrap();
        for path in [file, root.join("missing"), "relative".into()] {
            params["additionalDirectories"] = json!([first, path]);
            peer.error("session/new", params.clone(), -32602).await;
            if v2 {
                peer.error("session/options", params.clone(), -32602).await;
            }
        }
        params["additionalDirectories"] = json!([first, protected]);
        if v2 {
            peer.ok("session/options", params.clone()).await;
        }
        let mut observer = Client::new_version(&server, false, 4).await;
        assert_ok(&observer.rpc("session.attention.watch", json!({})).await);
        let failure = peer.error("session/new", params.clone(), -32602).await;
        assert!(failure.get("sessionId").is_none(), "{failure}");
        let summaries = json!({"includeClosed":true,"archived":"include"});
        assert_eq!(
            observer.rpc("session.summaries", summaries.clone()).await["result"],
            json!([])
        );
        assert!(observer.notices.is_empty(), "{:?}", observer.notices);
        params["additionalDirectories"] = json!([first]);
        let created = peer.ok("session/new", params.clone()).await;
        let id = created["sessionId"].as_str().unwrap();
        assert_eq!(directories(&server, id).await, std::slice::from_ref(&first));
        let mut existing = base.clone();
        existing["sessionId"] = json!(id);
        params["sessionId"] = json!(id);
        let mut other = directory_peer(&server, v2).await;
        other.ok("session/resume", existing.clone()).await;
        assert!(directories(&server, id).await.is_empty());
        other.finish().await;
        peer.ok("session/resume", params.clone()).await;
        assert_eq!(directories(&server, id).await, std::slice::from_ref(&first));
        let prompt =
            json!({"mode":"append","content":[{"type":"text","text":"Write short replies."}]});
        let get = json!({"sessionId":id});
        let mut bad = params.clone();
        bad["additionalDirectories"] = json!([next, protected]);
        let mut paired = bad.clone();
        paired["systemPrompt"] = prompt.clone();
        for method in ["session/resume", "session/load"] {
            if v2 && method == "session/load" {
                continue;
            }
            let before = native.rpc("session.host_config.get", get.clone()).await;
            assert_ok(&before);
            paired["systemPrompt"]["content"][0]["text"] = json!(format!("Rejected {method}"));
            let branch = json!({"sessionId":id,"branchId":"main"});
            let policy = native.rpc("session.permission.get", branch.clone()).await;
            assert_ok(&policy);
            if v2 {
                let mode = if policy["result"]["policy"]["preset"] == "read-only" {
                    "workspace-write"
                } else {
                    "read-only"
                };
                paired["configOptions"] = json!([{"configId":"mode","type":"id","value":mode}]);
                paired["replayFrom"] = json!({"type":"start"});
            }
            peer.reject_setup(method, bad.clone(), false).await;
            peer.reject_setup(method, paired.clone(), false).await;
            assert_eq!(
                native.rpc("session.permission.get", branch).await["result"],
                policy["result"]
            );
            assert_eq!(directories(&server, id).await, std::slice::from_ref(&first));
            assert_eq!(
                native.rpc("session.host_config.get", get.clone()).await["result"],
                before["result"]
            );
            let mut update = existing.clone();
            update["additionalDirectories"] = json!([next]);
            update["systemPrompt"] = prompt.clone();
            peer.ok(method, update.clone()).await;
            assert_eq!(directories(&server, id).await, std::slice::from_ref(&next));
            assert_eq!(
                native.rpc("session.host_config.get", get.clone()).await["result"]["appendSystemPrompt"],
                "Write short replies."
            );
            update["additionalDirectories"] = json!([]);
            peer.ok(method, update).await;
            assert!(directories(&server, id).await.is_empty());
            peer.ok(method, params.clone()).await;
            peer.ok(method, existing.clone()).await;
            assert!(directories(&server, id).await.is_empty());
            peer.ok(method, params.clone()).await;
        }
        let branch = json!({"sessionId":id,"branchId":"main"});
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":"main","text":"Hello"}),
                )
                .await,
        );
        assert_ok(&native.rpc("session.idle", branch).await);
        let mut observer = Client::new_version(&server, false, 4).await;
        assert_ok(&observer.rpc("session.attention.watch", json!({})).await);
        let failure = peer.error("session/fork", bad, -32602).await;
        assert!(failure.get("sessionId").is_none(), "{failure}");
        assert_eq!(
            observer.rpc("session.summaries", summaries).await["result"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(observer.notices.is_empty(), "{:?}", observer.notices);
        let copy = peer.ok("session/fork", existing.clone()).await;
        assert!(
            directories(&server, copy["sessionId"].as_str().unwrap())
                .await
                .is_empty()
        );
        existing["additionalDirectories"] = json!([next]);
        let copy = peer.ok("session/fork", existing).await;
        assert_eq!(
            directories(&server, copy["sessionId"].as_str().unwrap()).await,
            [next]
        );
        assert_eq!(directories(&server, id).await, [first]);
        peer.ok("session/list", json!({})).await;
        peer.finish().await;
        server.shutdown();
        server.join().await.unwrap();
    }
}
