use crate::support;

use dim_agent_capabilities::{defaults, defaults::adapters::MockTools};
use dim_agent_runtime::{AgentBuilder, AgentConfig, Feature};
use dim_app_server::{RunningServer, ServerConfig, serve};
use dim_client::{Client, Message};
use rutis::host::CtxHost;
use rutis_bridge::session::HostDispatch;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use support::*;

const PROVIDER: &str = "018ec73f-0000-7000-8000-00000000000c";

#[derive(Clone, Default)]
struct Sessions(Arc<OnceLock<Arc<dyn HostDispatch>>>);
struct SessionsConsumer {
    sessions: Sessions,
    service: rutis::host::Key<dyn HostDispatch>,
}
impl SessionsConsumer {
    fn new(names: &dim_agent_runtime::Names<'_>, sessions: Sessions) -> rutis::Result<Self> {
        Ok(Self {
            sessions,
            service: names.named("sessions")?,
        })
    }
}
impl rutis::host::DynPlugin for SessionsConsumer {
    fn name(&self) -> &str {
        "sessions-consumer"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.service.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let service = ctx.require_at(&self.service)?;
            let _ = self.sessions.0.set(service);
            Ok(rutis::host::Effect::Done)
        })
    }
}
impl Sessions {
    async fn launch(&self, request: Value) -> Value {
        let service = self.0.get().expect("a Session injected sessions");
        match service.invoke("launch", json!([request]).into()).unwrap() {
            rutis_bridge::session::Value::Reference(reply) if reply.is_future() => {
                reply.wait_async().await.unwrap().json().unwrap()
            }
            reply => panic!("sessions replies asynchronously: {:?}", reply.json()),
        }
    }
}

fn builder(sessions: &Sessions) -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_session_title::install(&mut builder);
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    let slot = sessions.clone();
    builder.require_feature(
        Feature::new("sessions-consumer").session("sessions-consumer", move |names| {
            Ok(Box::new(SessionsConsumer::new(names, slot.clone())?))
        }),
    );
    builder
}

async fn start(store: &Store) -> (RunningServer, Client, Sessions) {
    let sessions = Sessions::default();
    let server = serve(
        builder(&sessions),
        ServerConfig {
            product_home: Some(store.0.clone()),
            unix_path: Some(std::path::PathBuf::from("/tmp").join(format!(
                "dim-initial-title-{}/server.sock",
                uuid::Uuid::new_v4()
            ))),
            ..store.config()
        },
    )
    .await
    .unwrap();
    let mut client = client(&server).await;
    if client
        .rpc("provider.list", json!({}))
        .await
        .is_ok_and(|listed| !listed.to_string().contains(PROVIDER))
    {
        client.rpc("provider.create",json!({"providerId":PROVIDER,"displayName":"Initial title fixture",
            "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"anonymous"}},
            "models":[{"modelId":"main","displayName":"Main","status":"active","capabilities":dim_agent_types::CatalogCapabilities::with_limits(128_000,16_384)}],"enabled":true})).await.unwrap();
    }
    let _ = client
        .rpc(
            "provider.select",
            json!({"providerId":PROVIDER,"modelId":"main"}),
        )
        .await;
    client
        .rpc(
            "session.create",
            json!({"cwd":store.0,"tools":["wait"],"interactive":false,
                "permissionPolicy":{"preset":"full-access","allowedTools":[],"disallowedTools":[]}}),
        )
        .await
        .unwrap();
    (server, client, sessions)
}

async fn serve_rename(client: &mut Client, id: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let reply = client
                .rpc("session.rename", json!({"sessionId":id,"title":0}))
                .await;
            if reply.is_err_and(|error| dim_client::app_error(&error) == Some("invalid_params")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("SessionTitle serves rename");
}

async fn entry_of(client: &mut Client, id: &str) -> Value {
    let listed = client.rpc("session.summaries", json!({})).await.unwrap();
    listed
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["sessionId"] == id)
        .unwrap_or_else(|| panic!("session.summaries lists {id}: {listed}"))
        .clone()
}

async fn initial_title(client: &mut Client, id: &str, text: &str) {
    let entry = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let entry = entry_of(client, id).await;
            if entry["titleRevision"] != 0 {
                return entry;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the launch title is committed");
    assert_eq!(entry["title"], text, "{entry}");
    assert_eq!(entry["titleSource"], "manual", "{entry}");
    assert_eq!(entry["titleRevision"], 1, "{entry}");
}

async fn rename_and_observe(client: &mut Client, id: &str) {
    let renamed = when_served(
        client,
        "session.rename",
        json!({"sessionId":id,"title":"  Renamed by hand  "}),
    )
    .await;
    assert_eq!(renamed["title"], "Renamed by hand", "{renamed}");
    let entry = entry_of(client, id).await;
    assert_eq!(entry["title"], renamed["title"], "{entry}");
    assert_eq!(entry["titleSource"], "manual", "{entry}");
    assert_eq!(entry["titleRevision"], renamed["revision"], "{entry}");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(client.next().await.unwrap(), Message::Notice { method, params }
                if method == "session.notice" && params["sessionId"] == id
                    && params["kind"] == "title" && params["data"]["titleRevision"] == renamed["revision"])
            {
                return;
            }
        }
    })
    .await
    .expect("the attached client receives the rename notice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_requested_title_is_written_once_and_a_later_rename_wins() {
    let store = Store::new();
    let (server, mut client, sessions) = start(&store).await;
    let launched = sessions
        .launch(json!({"cwd":store.0,"origin":"automation","title":"Nightly build"}))
        .await;
    let id = launched["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("launch answers a session: {launched}"))
        .to_owned();
    client
        .rpc("session.attach", json!({"sessionId":id}))
        .await
        .unwrap();
    initial_title(&mut client, &id, "Nightly build").await;
    rename_and_observe(&mut client, &id).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, _) = start(&store).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let reply = client
                .rpc("session.rename", json!({"sessionId":id,"title":0}))
                .await;
            if reply.is_err_and(|error| dim_client::app_error(&error) == Some("invalid_params")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("SessionTitle serves rename after the reload");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, _) = start(&store).await;
    let listed = client.rpc("session.summaries", json!({})).await.unwrap();
    let entry = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["sessionId"] == id)
        .unwrap();
    assert_eq!(entry["title"], "Renamed by hand", "{entry}");
    assert_eq!(entry["titleSource"], "manual", "{entry}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_requested_title_is_bounded_by_max_length() {
    let store = Store::new();
    let (server, mut client, sessions) = start(&store).await;
    configure(&mut client, json!({"enabled":true,"maxLength":12})).await;
    let launched = sessions
        .launch(json!({"cwd":store.0,"title":"A name much longer than the bound."}))
        .await;
    let id = launched["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("launch answers a session: {launched}"))
        .to_owned();
    client
        .rpc("session.attach", json!({"sessionId":id}))
        .await
        .unwrap();
    initial_title(&mut client, &id, "A name much").await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_requested_title_with_a_control_character_writes_nothing() {
    let store = Store::new();
    let (server, mut client, sessions) = start(&store).await;
    let launched = sessions
        .launch(json!({"cwd":store.0,"title":"Nightly\u{7}build"}))
        .await;
    let id = launched["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("launch answers a session: {launched}"))
        .to_owned();
    client
        .rpc("session.attach", json!({"sessionId":id}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let reply = client
                .rpc("session.rename", json!({"sessionId":id,"title":0}))
                .await;
            if reply.is_err_and(|error| dim_client::app_error(&error) == Some("invalid_params")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("SessionTitle serves rename");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, _) = start(&store).await;
    let listed = client.rpc("session.summaries", json!({})).await.unwrap();
    let entry = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["sessionId"] == id)
        .unwrap();
    assert_eq!(entry["title"], Value::Null, "{entry}");
    assert_eq!(entry["titleRevision"], 0, "{entry}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_a_renamed_launch_stays_untitled_across_a_restart() {
    let store = Store::new();
    let (server, mut client, sessions) = start(&store).await;
    let launched = sessions
        .launch(json!({"cwd":store.0,"origin":"automation","title":"Nightly build"}))
        .await;
    let source = launched["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("launch answers a session: {launched}"))
        .to_owned();
    initial_title(&mut client, &source, "Nightly build").await;
    client
        .rpc("session.attach", json!({"sessionId":source}))
        .await
        .unwrap();
    rename_and_observe(&mut client, &source).await;

    let forked = client
        .rpc("session.fork", json!({"sessionId":source,"at":0}))
        .await
        .unwrap();
    let fork = forked["sessionId"].as_str().unwrap().to_owned();
    serve_rename(&mut client, &fork).await;
    let entry = entry_of(&mut client, &fork).await;
    assert_eq!(entry["origin"], "client", "{entry}");
    assert_eq!(entry["title"], Value::Null, "{entry}");
    assert_eq!(entry["titleRevision"], 0, "{entry}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, _) = start(&store).await;
    client
        .rpc("session.attach", json!({"sessionId":fork}))
        .await
        .unwrap();
    serve_rename(&mut client, &fork).await;
    let loaded = server
        .agent()
        .unwrap()
        .get_session(&fork)
        .expect("the attached fork is loaded")
        .config()
        .initial_title
        .clone();
    assert_eq!(loaded, None, "the fork's record carries no seed");
    let entry = entry_of(&mut client, &fork).await;
    assert_eq!(entry["title"], Value::Null, "{entry}");
    assert_eq!(entry["titleRevision"], 0, "{entry}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_an_untouched_launch_stays_untitled_across_a_restart() {
    let store = Store::new();
    let (server, mut client, sessions) = start(&store).await;
    let launched = sessions
        .launch(json!({"cwd":store.0,"origin":"automation","title":"Nightly build"}))
        .await;
    let source = launched["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("launch answers a session: {launched}"))
        .to_owned();
    client
        .rpc("session.attach", json!({"sessionId":source}))
        .await
        .unwrap();
    initial_title(&mut client, &source, "Nightly build").await;

    let forked = client
        .rpc("session.fork", json!({"sessionId":source,"at":0}))
        .await
        .unwrap();
    let fork = forked["sessionId"].as_str().unwrap().to_owned();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, _) = start(&store).await;
    client
        .rpc("session.attach", json!({"sessionId":fork}))
        .await
        .unwrap();
    serve_rename(&mut client, &fork).await;
    let entry = entry_of(&mut client, &fork).await;
    assert_eq!(entry["title"], Value::Null, "{entry}");
    assert_eq!(entry["titleRevision"], 0, "{entry}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
