pub mod auth;
mod commands;
mod config;
mod content;
mod gateway;
mod goal;
mod interaction;
mod lody;
mod mcp;
mod outbox;
mod projection;
mod protocol;
mod providers;
mod rpc;

use agent_client_protocol::{
    Agent, Builder, ConnectTo, Error, NullClose, NullHandler, NullRun, Protocol, UntypedMessage,
    schema::ProtocolVersion,
};
use dim_client::Client;
use futures_util::{SinkExt, StreamExt};
use rutis::host::ErrorKind;
use rutis::{Ctx, Plugin};
use std::{
    future::Future,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Semaphore, mpsc, oneshot},
};
use tokio_util::{
    bytes::BytesMut,
    codec::{Decoder, FramedRead, FramedWrite, LinesCodec, LinesCodecError},
    sync::CancellationToken,
    task::TaskTracker,
};

const FRAME_LIMIT: usize = 16 * 1024 * 1024;
const FRAME_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const MCP_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const TASK_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

pub struct Io {
    pub reader: Box<dyn AsyncRead + Unpin + Send>,
    pub writer: Box<dyn AsyncWrite + Unpin + Send>,
}

struct Inputs {
    client: Client,
    io: Io,
    agent_id: Option<String>,
    version: String,
    done: oneshot::Sender<dim_client::Result<()>>,
    login: Option<auth::Login>,
    protocols: Protocols,
}

pub struct AcpGateway(Mutex<Option<Inputs>>);

impl AcpGateway {
    pub fn new(
        client: Client,
        io: Io,
        agent_id: Option<String>,
        version: String,
    ) -> (Self, oneshot::Receiver<dim_client::Result<()>>) {
        let (done, finished) = oneshot::channel();
        (
            Self(Mutex::new(Some(Inputs {
                client,
                io,
                agent_id,
                version,
                done,
                login: None,
                protocols: Protocols::V1,
            }))),
            finished,
        )
    }

    pub fn login(self, login: auth::Login) -> Self {
        self.0.lock().unwrap().as_mut().unwrap().login = Some(login);
        self
    }

    #[cfg(feature = "testing")]
    pub fn protocol_v2(self) -> Self {
        self.0.lock().unwrap().as_mut().unwrap().protocols = Protocols::V1WithV2;
        self
    }
}

impl Plugin for AcpGateway {
    type Deps = ();

    fn name(&self) -> &str {
        "AcpGateway"
    }

    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        let inputs =
            self.0.lock().unwrap().take().ok_or_else(|| {
                ErrorKind::PluginFailed("AcpGateway I/O was already taken".into())
            })?;
        let stop = CancellationToken::new();
        let tasks = TaskTracker::new();
        let closing = stop.clone();
        let draining = tasks.clone();
        ctx.effect(move || async move {
            closing.cancel();
            draining.close();
            draining.wait().await;
            Ok(())
        })?;
        tasks.spawn(async move {
            let Inputs {
                client,
                io,
                agent_id,
                version,
                done,
                login,
                protocols,
            } = inputs;
            let result = serve(client, io, agent_id, version, login, protocols, stop).await;
            let _ = done.send(result);
        });
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Protocols {
    V1,
    #[cfg(feature = "testing")]
    V1WithV2,
}

impl Protocols {
    fn native_features(self) -> &'static [&'static str] {
        #[cfg(feature = "testing")]
        if matches!(self, Self::V1WithV2) {
            return &[
                dim_agent_types::USAGE_SOURCE_FEATURE,
                dim_agent_types::TOOL_LIVE_FEATURE,
            ];
        }
        &[dim_agent_types::USAGE_SOURCE_FEATURE]
    }

    fn router(self, v1: Side) -> agent_client_protocol::AgentProtocolRouter {
        let router = Agent.protocol_router();
        #[cfg(feature = "testing")]
        {
            if matches!(self, Self::V1WithV2) {
                let v2 = Side {
                    protocol: ProtocolVersion::V2,
                    ..v1.clone()
                };
                return router.with_v1(v1).with_v2(v2);
            }
        }
        router.with_v1(v1)
    }
}

#[derive(Clone)]
struct Side {
    protocol: ProtocolVersion,
    rpc: rpc::Rpc,
    mcp: mcp::Bindings,
    tasks: TaskTracker,
    stop: CancellationToken,
    work_stop: CancellationToken,
    agent_id: Option<String>,
    version: String,
    login: Option<auth::Login>,
    outbox: outbox::Outbox,
}

impl agent_client_protocol::ConnectTo<agent_client_protocol::Client> for Side {
    async fn connect_to(
        self,
        client: impl agent_client_protocol::ConnectTo<agent_client_protocol::Agent>,
    ) -> Result<(), Error> {
        #[cfg(feature = "testing")]
        if self.protocol == ProtocolVersion::V2 {
            return self.connect(Agent.v2(), client).await;
        }
        self.connect(Agent.v1(), client).await
    }
}

impl Side {
    async fn connect<P: Protocol>(
        self,
        builder: Builder<Agent, NullHandler, NullRun, NullClose, P>,
        client: impl ConnectTo<Agent>,
    ) -> Result<(), Error> {
        let (incoming, messages) = mpsc::channel(128);
        let notifications = incoming.clone();
        let foreground = incoming.clone();
        let foreground_stop = self.stop.clone();
        let replies = self.outbox.clone();
        let protocol = self.protocol;
        let foreground_outbox = self.outbox.clone();
        let foreground_tasks = self.tasks.clone();
        let reply_tasks = self.tasks.clone();
        let reply_stop = self.work_stop.clone();
        let requests = Arc::new(Semaphore::new(128));
        builder
            .name("Dim ACP Gateway")
            .on_receive_request(
                async move |request: UntypedMessage, responder, _cx| {
                    let permit = requests.clone().try_acquire_owned().ok();
                    let admitted = permit.is_some();
                    let responder = outbox::Reply::new(
                        responder.into_raw(),
                        replies.clone(),
                        &reply_tasks,
                        reply_stop.clone(),
                        protocol,
                        permit,
                    );
                    if !admitted {
                        return responder.respond_with_error(Error::new(
                            -32001,
                            "ACP has 128 requests in flight",
                        ));
                    }
                    if let Err(error) =
                        incoming.try_send(gateway::Incoming::Request(request, Box::new(responder)))
                        && let gateway::Incoming::Request(_, responder) = error.into_inner()
                    {
                        (*responder)
                            .respond_with_error(Error::new(-32001, "ACP request queue is full"))?;
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                async move |notification: UntypedMessage, _cx| {
                    notifications
                        .try_send(gateway::Incoming::Notification(notification))
                        .map_err(|_| Error::new(-32001, "ACP notification queue is full"))?;
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(client, async move |cx| {
                let native = self
                    .rpc
                    .subscribe(self.protocol)
                    .inspect_err(|error| self.outbox.fail(error))?;
                gateway::Gateway::new(
                    self.rpc,
                    cx.into(),
                    self.protocol,
                    foreground,
                    foreground_tasks,
                    foreground_stop,
                    self.work_stop,
                    self.agent_id,
                    self.version,
                    self.login,
                    foreground_outbox,
                    self.mcp,
                )
                .run(messages, native)
                .await
                .inspect_err(|error| self.outbox.fail(error))
            })
            .await
    }
}

enum DecodedFrame {
    Line(String),
    TooLarge,
}

struct AcpLineCodec(LinesCodec);

impl Decoder for AcpLineCodec {
    type Item = DecodedFrame;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match self.0.decode(src) {
            Ok(Some(line)) => Ok(Some(DecodedFrame::Line(line))),
            Ok(None) => Ok(None),
            Err(LinesCodecError::MaxLineLengthExceeded) => Ok(Some(DecodedFrame::TooLarge)),
            Err(LinesCodecError::Io(error)) => Err(error),
        }
    }

    fn decode_eof(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match self.0.decode_eof(src) {
            Ok(Some(line)) => Ok(Some(DecodedFrame::Line(line))),
            Ok(None) => Ok(None),
            Err(LinesCodecError::MaxLineLengthExceeded) => Ok(Some(DecodedFrame::TooLarge)),
            Err(LinesCodecError::Io(error)) => Err(error),
        }
    }
}

#[derive(serde::Serialize)]
struct FrameTooLargeFrame {
    jsonrpc: &'static str,
    id: Option<()>,
    error: FrameTooLargeError,
}

#[derive(serde::Serialize)]
struct FrameTooLargeError {
    code: i32,
    message: &'static str,
    data: FrameTooLargeData,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct FrameTooLargeData {
    code: &'static str,
    max_bytes: usize,
}

fn frame_too_large_line() -> String {
    serde_json::to_string(&FrameTooLargeFrame {
        jsonrpc: "2.0",
        id: None,
        error: FrameTooLargeError {
            code: -32600,
            message: "ACP frame exceeds 16 MiB limit",
            data: FrameTooLargeData {
                code: "frame_too_large",
                max_bytes: FRAME_LIMIT,
            },
        },
    })
    .expect("frame_too_large error frame serializes")
}

async fn write_frame(
    writer: &tokio::sync::Mutex<FramedWrite<Box<dyn AsyncWrite + Unpin + Send>, LinesCodec>>,
    line: String,
) -> io::Result<()> {
    if line.len() > FRAME_LIMIT {
        return Err(io::Error::other("ACP frame exceeds 16 MiB"));
    }
    let mut writer = writer.lock().await;
    tokio::time::timeout(FRAME_WRITE_TIMEOUT, writer.send(line))
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "ACP writer did not flush a frame within five seconds",
            )
        })?
        .map_err(io::Error::other)
}

async fn serve(
    client: Client,
    io: Io,
    agent_id: Option<String>,
    version: String,
    login: Option<auth::Login>,
    protocols: Protocols,
    stop: CancellationToken,
) -> dim_client::Result<()> {
    let tasks = TaskTracker::new();
    let native_tasks = TaskTracker::new();
    let work_stop = CancellationToken::new();
    let native_stop = CancellationToken::new();
    let writer = Arc::new(tokio::sync::Mutex::new(FramedWrite::new(
        io.writer,
        LinesCodec::new(),
    )));
    let incoming_writer = writer.clone();
    let incoming_frames = futures_util::stream::unfold(
        FramedRead::new(
            io.reader,
            AcpLineCodec(LinesCodec::new_with_max_length(FRAME_LIMIT)),
        ),
        move |mut reader| {
            let writer = incoming_writer.clone();
            async move {
                loop {
                    match reader.next().await {
                        Some(Ok(DecodedFrame::Line(line))) => return Some((Ok(line), reader)),
                        Some(Ok(DecodedFrame::TooLarge)) => {
                            if let Err(error) = write_frame(&writer, frame_too_large_line()).await {
                                return Some((Err(error), reader));
                            }
                        }
                        Some(Err(error)) => return Some((Err(error), reader)),
                        None => return None,
                    }
                }
            }
        },
    );
    let outbox = outbox::Outbox::default();
    let flushed = outbox.clone();
    let outgoing = futures_util::sink::unfold(writer, move |writer, line: String| {
        let flushed = flushed.clone();
        async move {
            write_frame(&writer, line.clone()).await?;
            flushed.flushed(&line);
            Ok(writer)
        }
    });
    let (rpc, failed) = rpc::Rpc::start(
        client,
        &native_tasks,
        native_stop.clone(),
        protocols.native_features(),
    );
    let mcp = mcp::Bindings::start(rpc.clone(), &tasks, work_stop.clone());
    let connection = protocols
        .router(Side {
            protocol: ProtocolVersion::V1,
            rpc: rpc.clone(),
            mcp: mcp.clone(),
            tasks: tasks.clone(),
            stop: stop.clone(),
            work_stop: work_stop.clone(),
            agent_id,
            version,
            login,
            outbox: outbox.clone(),
        })
        .connect_to(agent_client_protocol::Lines::new(
            Box::pin(outgoing),
            Box::pin(incoming_frames),
        ));
    let result = {
        tokio::pin!(connection);
        tokio::select! {
            biased;
            Ok(()) = failed => Err(rpc::unavailable().into()),
            result = &mut connection => result.map_err(Into::into),
            () = work_stop.cancelled() => drain_connection(&mut connection).await,
            () = stop.cancelled() => {
                if rpc.waiting_for_subscription() {
                    Ok(())
                } else {
                    drain_connection(&mut connection).await
                }
            }
            () = outbox.failed() => Err(outbox.error().into()),
        }
    };
    work_stop.cancel();
    let _ = tokio::time::timeout(MCP_CLOSE_TIMEOUT, mcp.close()).await;
    tasks.close();
    let _ = tokio::time::timeout(TASK_DRAIN_TIMEOUT, tasks.wait()).await;
    native_stop.cancel();
    native_tasks.close();
    native_tasks.wait().await;
    let _ = tokio::time::timeout(TASK_DRAIN_TIMEOUT, tasks.wait()).await;
    outbox.failure().map_or(result, |error| Err(error.into()))
}

async fn drain_connection(
    connection: &mut (impl Future<Output = Result<(), Error>> + Unpin),
) -> dim_client::Result<()> {
    let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, connection).await;
    Ok(())
}

#[cfg(feature = "testing")]
pub mod lookup_gate {
    use super::*;
    use std::{collections::HashMap, sync::LazyLock};

    type Gate = (oneshot::Sender<()>, oneshot::Receiver<()>);
    static GATES: LazyLock<Mutex<HashMap<String, Gate>>> = LazyLock::new(Mutex::default);

    pub fn install(id: String) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (ready, paused) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        assert!(GATES.lock().unwrap().insert(id, (ready, resume)).is_none());
        (paused, release)
    }

    pub(crate) async fn pause(id: &str) {
        let gate = GATES.lock().unwrap().remove(id);
        if let Some((ready, resume)) = gate {
            let _ = ready.send(());
            let _ = resume.await;
        }
    }
}
