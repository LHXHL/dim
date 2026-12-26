use crate::client::{Client, Message};
use crate::plugins::Signals;
use crate::{Result, args::Options};
use dim_agent_types::ModelId;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

fn model_id(reference: &str) -> Result<ModelId> {
    let Some((provider_id, model_id)) = reference.split_once('/') else {
        return Err("--model must be PROVIDER/MODEL".into());
    };
    if provider_id.is_empty() || model_id.is_empty() {
        return Err("--model must be PROVIDER/MODEL".into());
    }
    Ok(ModelId {
        provider_id: provider_id.to_owned(),
        model_id: model_id.to_owned(),
    })
}

fn print_line(output: &mut impl std::io::Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *output, value)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

async fn send_close(client: &mut Client, connection_id: &str) -> Result<u64> {
    client
        .send(
            "modality.realtime.close",
            json!({"connectionId": connection_id}),
        )
        .await
}

enum Step {
    Signal,
    Line(std::io::Result<Option<String>>),
    Message(dim_client::Result<Message>),
}

const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub(crate) async fn run(client: &mut Client, options: &Options, operation: &str) -> Result<i32> {
    run_with(
        client,
        options,
        operation,
        tokio::io::stdin(),
        std::io::stdout(),
    )
    .await
}

pub(crate) async fn run_with<R, W>(
    client: &mut Client,
    options: &Options,
    operation: &str,
    input: R,
    mut output: W,
) -> Result<i32>
where
    R: tokio::io::AsyncRead + Unpin,
    W: std::io::Write,
{
    let mut signals = Signals::listen()?;
    let mut params = json!({"operation": operation, "params": {}});
    if let Some(reference) = &options.model {
        let model = model_id(reference)?;
        params["model"] = json!({"providerId": model.provider_id, "modelId": model.model_id});
    }
    let id = client.send("modality.realtime.open", params).await?;
    let result = tokio::select! {
        reply = client.response(id) => reply?,
        _ = signals.received() => return Ok(130),
    };
    let connection_id = result["connectionId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let direct = result["transport"] == "direct";
    if direct {
        print_line(
            &mut output,
            result.get("connection").unwrap_or(&Value::Null),
        )?;
    }
    let mut stdin = BufReader::new(input).lines();
    let mut closing: Option<u64> = None;
    loop {
        let step = match closing {
            Some(_) => tokio::select! {
                _ = signals.received() => return Ok(0),
                message = client.next() => Step::Message(message),
                _ = tokio::time::sleep(CLOSE_WAIT) => return Ok(0),
            },
            None => tokio::select! {
                _ = signals.received() => Step::Signal,
                line = stdin.next_line() => Step::Line(line),
                message = client.next() => Step::Message(message),
            },
        };
        match step {
            Step::Signal => closing = Some(send_close(client, &connection_id).await?),
            Step::Line(line) => match line? {
                None => closing = Some(send_close(client, &connection_id).await?),
                Some(line) => {
                    if direct || line.trim().is_empty() {
                        continue;
                    }
                    let data: Value = serde_json::from_str(&line)
                        .map_err(|_| "Each stdin line must be one JSON value")?;
                    client
                        .send(
                            "modality.realtime.send",
                            json!({
                                "connectionId": connection_id,
                                "frame": {"kind": "text", "data": data},
                            }),
                        )
                        .await?;
                }
            },
            Step::Message(message) => match message? {
                Message::Notice { method, params } => match method.as_str() {
                    "modality.realtime.event" => print_line(&mut output, &params["event"])?,
                    "modality.realtime.ended" => {
                        print_line(&mut output, &params)?;
                        return Ok(0);
                    }
                    _ => {}
                },
                Message::Response { id, result } => {
                    if Some(id) == closing {
                        if result.is_err() {
                            return Ok(0);
                        }
                    } else if let Err(error) = result {
                        eprintln!("{}", error.message);
                        return Ok(1);
                    }
                }
            },
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use dim_client::{ConnectionConfig, Server};
    use std::io::{BufRead, BufReader, Write as _};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use tokio::io::AsyncWriteExt;

    const PATIENCE: Duration = Duration::from_secs(10);

    fn hello_result() -> Value {
        json!({
            "instanceId": "scripted",
            "serverVersion": "test",
            "protocolVersion": 4,
            "features": ["session.create", "session.history"],
            "daemonProfile": {"kind": "product"},
        })
    }

    struct Script {
        home: tempfile::TempDir,
        socket: PathBuf,
        daemon: Option<std::thread::JoinHandle<()>>,
    }

    impl Script {
        fn start(flow: impl FnOnce(&mut Wire) + Send + 'static) -> Self {
            let home = tempfile::tempdir().unwrap();
            let socket = home.path().join("daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
            let daemon = std::thread::spawn(move || {
                let (stream, _) = listener.accept().expect("the CLI connected");
                stream
                    .set_read_timeout(Some(Duration::from_millis(100)))
                    .unwrap();
                flow(&mut Wire(BufReader::new(stream)));
            });
            Self {
                home,
                socket,
                daemon: Some(daemon),
            }
        }

        async fn client(&self) -> Client {
            let config = ConnectionConfig {
                endpoint: self.socket.clone(),
                server: Server {
                    program: PathBuf::from("dimcode"),
                    embedded: false,
                },
                profile: None,
                client_kind: "cli",
                client_name: "dimcode",
                protocol_version: 4,
            };
            let mut client = Client::open(&config, false).await.unwrap();
            client.hello().await.unwrap();
            client
        }

        fn home(&self) -> &Path {
            self.home.path()
        }

        fn join(&mut self) {
            if let Some(daemon) = self.daemon.take() {
                daemon.join().unwrap();
            }
        }
    }

    struct Wire(BufReader<std::os::unix::net::UnixStream>);

    impl Wire {
        fn frame(&mut self) -> Value {
            self.next_frame().expect("the CLI closed before a frame")
        }

        fn next_frame(&mut self) -> Option<Value> {
            let deadline = Instant::now() + PATIENCE;
            let mut line = String::new();
            loop {
                match self.0.read_line(&mut line) {
                    Ok(0) => return None,
                    Ok(_) => return Some(serde_json::from_str(&line).unwrap()),
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        assert!(
                            Instant::now() < deadline,
                            "the CLI sent nothing within {PATIENCE:?}"
                        );
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {
                        return None;
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        }

        fn reply(&mut self, request: &Value, result: Value) {
            self.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
        }

        fn error(&mut self, request: &Value, message: &str) {
            self.send(json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "error": {"code": -32000, "message": message},
            }));
        }

        fn notice(&mut self, method: &str, params: Value) {
            self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
        }

        fn send(&mut self, value: Value) {
            let written =
                writeln!(self.0.get_mut(), "{value}").and_then(|()| self.0.get_mut().flush());
            if let Err(error) = written {
                assert!(
                    matches!(
                        error.kind(),
                        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                    ),
                    "{error}"
                );
            }
        }
    }

    fn options(home: &Path, model: Option<&str>) -> Options {
        let mut arguments = vec![
            "--home".to_owned(),
            home.to_str().unwrap().to_owned(),
            "realtime".to_owned(),
        ];
        if let Some(model) = model {
            arguments.extend(["--model".to_owned(), model.to_owned()]);
        }
        Options::parse(arguments.into_iter()).unwrap()
    }

    fn lines(output: Vec<u8>) -> Vec<Value> {
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_prints_events_and_closes_on_eof() {
        let (sent, sent_rx) = std::sync::mpsc::channel();
        let mut script = Script::start(move |wire| {
            let hello = wire.frame();
            assert_eq!(hello["method"], "hello");
            wire.reply(&hello, hello_result());
            let open = wire.frame();
            assert_eq!(open["method"], "modality.realtime.open");
            assert_eq!(open["params"]["operation"], "voice");
            assert_eq!(open["params"]["params"], json!({}));
            assert_eq!(
                open["params"]["model"],
                json!({"providerId": "step-plan", "modelId": "stepaudio-2.5-realtime"})
            );
            wire.reply(&open, json!({"connectionId": "rc_1", "transport": "relay"}));
            let send = wire.frame();
            assert_eq!(send["method"], "modality.realtime.send");
            assert_eq!(send["params"]["connectionId"], "rc_1");
            assert_eq!(
                send["params"]["frame"],
                json!({"kind": "text", "data": {"type": "session.update", "session": {"instructions": "hi"}}})
            );
            wire.reply(&send, json!({}));
            sent.send(()).unwrap();
            wire.notice(
                "modality.realtime.event",
                json!({"connectionId": "rc_1", "event": {"type": "session.created"}}),
            );
            wire.notice(
                "modality.realtime.event",
                json!({"connectionId": "rc_1", "event": {"type": "response.text.delta", "delta": "hi"}}),
            );
            let close = wire.frame();
            assert_eq!(close["method"], "modality.realtime.close");
            assert_eq!(close["params"]["connectionId"], "rc_1");
            wire.reply(&close, json!({}));
            wire.notice(
                "modality.realtime.ended",
                json!({"connectionId": "rc_1", "reason": "closed"}),
            );
        });
        let mut client = script.client().await;
        let (input, mut feed) = tokio::io::duplex(4096);
        feed.write_all(b"{\"type\":\"session.update\",\"session\":{\"instructions\":\"hi\"}}\n")
            .await
            .unwrap();
        let eof = async move {
            tokio::task::spawn_blocking(move || {
                sent_rx
                    .recv_timeout(PATIENCE)
                    .expect("the frame reached the daemon")
            })
            .await
            .unwrap();
            drop(feed);
        };
        let mut output = Vec::new();
        let options = options(script.home(), Some("step-plan/stepaudio-2.5-realtime"));
        let (code, ()) = tokio::join!(
            run_with(&mut client, &options, "voice", input, &mut output),
            eof
        );
        let code = code.unwrap();
        assert_eq!(code, 0);
        assert_eq!(
            lines(output),
            vec![
                json!({"type": "session.created"}),
                json!({"type": "response.text.delta", "delta": "hi"}),
                json!({"connectionId": "rc_1", "reason": "closed"}),
            ]
        );
        script.join();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_error_reply_ends_the_command() {
        let mut script = Script::start(|wire| {
            let hello = wire.frame();
            wire.reply(&hello, hello_result());
            let open = wire.frame();
            assert_eq!(open["method"], "modality.realtime.open");
            wire.error(&open, "No available adapter serves realtime.voice");
            assert!(
                wire.next_frame().is_none(),
                "the command sent after an error reply"
            );
        });
        let mut client = script.client().await;
        let mut output = Vec::new();
        let options = options(script.home(), None);
        let error = run_with(&mut client, &options, "voice", &b""[..], &mut output)
            .await
            .expect_err("an error reply is the command's error");
        assert!(
            error
                .to_string()
                .contains("No available adapter serves realtime.voice"),
            "{error}"
        );
        assert!(output.is_empty());
        drop(client);
        script.join();
    }
}
