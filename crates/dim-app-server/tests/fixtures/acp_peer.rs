use super::*;
use rutis::host::FiberView;
use tokio::io::DuplexStream;

pub(crate) struct Peer {
    pub(super) stream: BufReader<DuplexStream>,
    pub(super) root: rutis::Ctx,
    pub(super) mounted: FiberView,
    pub(super) finished: oneshot::Receiver<dim_client::Result<()>>,
    pub(super) updates: Vec<Value>,
    pub(super) next_id: u64,
}

impl Peer {
    pub(super) async fn connect(server: &RunningServer) -> Self {
        Self::connect_as(server, None).await
    }

    pub(super) async fn connect_as(server: &RunningServer, agent_id: Option<String>) -> Self {
        Self::connect_to(server.unix_path.clone().unwrap(), agent_id).await
    }

    pub(super) async fn connect_to(endpoint: std::path::PathBuf, agent_id: Option<String>) -> Self {
        let native = dim_client::Client::connect_with_features(
            &dim_client::ConnectionConfig {
                endpoint,
                server: dim_client::Server {
                    program: "unused".into(),
                    embedded: false,
                },
                profile: None,
                client_kind: "other",
                client_name: "AcpGateway",
                protocol_version: 3,
            },
            &[
                dim_agent_types::USAGE_SOURCE_FEATURE,
                dim_agent_types::TOOL_LIVE_FEATURE,
            ],
        )
        .await
        .unwrap();
        Self::mount(native, agent_id).await
    }

    pub(super) async fn mount(native: dim_client::Client, agent_id: Option<String>) -> Self {
        let (peer, gateway) = tokio::io::duplex(65536);
        let (reader, writer) = tokio::io::split(gateway);
        let (gateway, finished) = AcpGateway::new(
            native,
            Io {
                reader: Box::new(reader),
                writer: Box::new(writer),
            },
            agent_id,
            env!("CARGO_PKG_VERSION").into(),
        );
        let root = rutis::Ctx::root().unwrap();
        let mounted = root.plugin(
            gateway
                .login(dim_acp::auth::Login {
                    directory: String::new(),
                    redirect_uri: String::new(),
                    open_browser: Some(|_| panic!("no browser login expected")),
                    terminal_args: None,
                })
                .protocol_v2(),
        );
        (&mounted).await.unwrap();
        Self {
            stream: BufReader::new(peer),
            root,
            mounted,
            finished,
            updates: Vec::new(),
            next_id: 0,
        }
    }

    pub(super) async fn initialize(&mut self) -> Value {
        let init = self
            .ok(
                "initialize",
                json!({"protocolVersion":2,"info":{"name":"test","version":"1"}}),
            )
            .await;
        assert_eq!(init["protocolVersion"], 2);
        init
    }

    pub(super) async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let frame = json!({"jsonrpc":"2.0","method":method,"id":self.next_id,"params":params});
        self.stream
            .get_mut()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
        self.next_id
    }

    pub(super) async fn notify(&mut self, method: &str, params: Value) {
        let frame = json!({"jsonrpc":"2.0","method":method,"params":params});
        self.stream
            .get_mut()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }

    pub(super) async fn read(&mut self) -> Value {
        let mut line = String::new();
        let count = settled("ACP frame", self.stream.read_line(&mut line))
            .await
            .unwrap();
        assert_ne!(count, 0, "unexpected ACP EOF");
        serde_json::from_str(&line).unwrap()
    }

    pub(super) fn update(&mut self, frame: Value) {
        assert_eq!(frame["method"], "session/update", "{frame}");
        let update = &frame["params"]["update"];
        assert_ne!(update["sessionUpdate"], "current_mode_update");
        self.updates.push(update.clone());
    }

    pub(super) async fn reply(&mut self, id: u64) -> Value {
        loop {
            let frame = self.read().await;
            if frame["id"] == id {
                return frame;
            }
            self.update(frame);
        }
    }

    pub(super) async fn ok(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params).await;
        let frame = self.reply(id).await;
        assert!(frame["result"].is_object(), "{method}: {frame}");
        frame["result"].clone()
    }

    pub(super) async fn answer_interaction(&mut self, request: &Value, result: Value) {
        let frame = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
        self.stream
            .get_mut()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }

    pub(super) fn states(&self) -> Vec<&str> {
        self.updates
            .iter()
            .filter_map(|u| u["state"].as_str())
            .collect()
    }

    pub(crate) async fn finish(mut self) {
        self.stream.get_mut().shutdown().await.unwrap();
        settled("gateway shutdown", self.finished)
            .await
            .unwrap()
            .unwrap();
        self.mounted.dispose().await.unwrap();
        self.root.shutdown().await.unwrap();
        loop {
            let mut trailing = String::new();
            if settled("ACP EOF", self.stream.read_line(&mut trailing))
                .await
                .unwrap()
                == 0
            {
                break;
            }
            let frame: Value = serde_json::from_str(&trailing).unwrap();
            assert_eq!(
                frame["params"]["update"]["sessionUpdate"], "usage_update",
                "unexpected trailing frame {trailing}"
            );
        }
    }
}
