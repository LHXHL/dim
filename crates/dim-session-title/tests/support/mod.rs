#![allow(
    dead_code,
    reason = "each test binary uses the helpers it needs; the rest are shared, and a binary that uses all of them would leave the expectation unfulfilled"
)]
use axum::{Json, body::Body, extract::State};
use dim_app_server::{RunningServer, ServerConfig};
use dim_client::{Client, ConnectionConfig, Message, Server};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::sync::{mpsc, oneshot};

pub struct Store(pub PathBuf);
impl Store {
    pub fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let path = PathBuf::from("/tmp").join(format!("dim-title-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(path.canonicalize().unwrap())
    }
    pub fn config(&self) -> ServerConfig {
        ServerConfig {
            database_path: Some(self.0.join("dimcode.sqlite")),
            ..Default::default()
        }
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub async fn client(server: &RunningServer) -> Client {
    Client::connect(&ConnectionConfig {
        endpoint: server.unix_path.as_ref().unwrap().clone(),
        server: Server {
            program: "dimcode".into(),
            embedded: true,
        },
        profile: None,
        client_kind: "other",
        client_name: "SessionTitle flow",
        protocol_version: 4,
    })
    .await
    .unwrap()
}

pub fn waiting(error: &dim_client::Error) -> bool {
    matches!(
        dim_client::app_error(error),
        Some("unknown_method" | "service_reloading")
    )
}

pub async fn when_served(client: &mut Client, method: &str, params: Value) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match client.rpc(method, params.clone()).await {
                Ok(value) => return value,
                Err(error) if waiting(&error) => tokio::time::sleep(Duration::from_millis(5)).await,
                Err(error) => panic!("{method}: {error}"),
            }
        }
    })
    .await
    .expect("the Session method becomes available")
}

pub type Request = (Value, oneshot::Sender<String>);

pub async fn complete(
    State(sent): State<mpsc::UnboundedSender<Request>>,
    Json(request): Json<Value>,
) -> axum::response::Response {
    let (release, reply) = oneshot::channel();
    sent.send((request, release)).unwrap();
    axum::response::Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(futures_util::stream::once(async move {
            let text = reply.await?;
            Ok::<_, oneshot::error::RecvError>(format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"id":"title", "choices":[{"index":0,
                    "delta":{"content":text}, "finish_reason":"stop"}]})
            ))
        })))
        .unwrap()
}

pub async fn configure(client: &mut Client, document: Value) {
    let read = client
        .rpc(
            "settings.read",
            json!({"source":"session-title","scope":"user"}),
        )
        .await
        .unwrap();

    client
        .rpc(
            "settings.update",
            json!({"source":"session-title","scope":"user",
        "expectedRevision":read["revision"],"document":document}),
        )
        .await
        .unwrap();
}

pub async fn import_image(client: &mut Client, session: &str, home: &std::path::Path) -> Value {
    let path = home.join("image.png");
    std::fs::write(&path, b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x02\x00\x00\x00\x02\x08\x02\x00\x00\x00\xfd\xd4\x9a\x73\x00\x00\x00\x10\x49\x44\x41\x54\x78\xda\x63\xf8\xcf\x00\x04\xff\x19\x20\x14\x00\x1b\xf2\x03\xfd\x3e\x97\x5d\xa4\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82").unwrap();
    client
        .rpc(
            "attachment.import",
            json!({"sessionId":session,"path":path,"image":true}),
        )
        .await
        .unwrap()["image"]
        .clone()
}

pub async fn summary(client: &mut Client, session: &str) -> Value {
    let listed = client.rpc("session.summaries", json!({})).await.unwrap();
    listed
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["sessionId"] == session)
        .unwrap_or_else(|| panic!("session.summaries lists {session}: {listed}"))
        .clone()
}

pub async fn titled_by_notice(
    client: &mut Client,
    session: &str,
    ready: impl Fn(&Value) -> bool,
) -> Value {
    let mut held = std::collections::VecDeque::new();
    let waited = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let entry = summary(client, session).await;
            let announced = held.iter().chain(client.notices.iter()).any(|message| {
                matches!(message,
                    Message::Notice { method, params }
                    if method == "session.notice" && params["sessionId"] == session
                        && params["kind"] == "title"
                        && params["data"]["titleRevision"] == entry["titleRevision"])
            });
            if announced && ready(&entry) {
                return entry;
            }
            match client.next().await {
                Ok(message) => held.push_back(message),
                Err(error) => panic!("the title notice of {session}: {error}"),
            }
        }
    })
    .await;
    for message in held {
        client.notices.push_back(message);
    }
    waited.expect("the committed title and notice arrive")
}
