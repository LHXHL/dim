use super::{DIAGNOSTIC_BYTES, McpServerError, Result};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use bytes::BytesMut;
use dim_agent_capabilities::host_platform::{
    HostPlatform, ReadOutputRequest, ShellWrite, SpawnConfine, SpawnRequest, SpawnStdin,
    StderrSink, StderrTailRequest, StdoutSink, TaskRequest, WaitRequest, WaitStatus,
};
use rmcp::{
    RoleClient,
    service::{RxJsonRpcMessage, TxJsonRpcMessage},
    transport::{Transport, async_rw::JsonRpcMessageCodec},
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex as StdMutex},
};
use tokio::sync::Mutex;
use tokio_util::{
    codec::{Decoder, Encoder},
    sync::CancellationToken,
};

#[derive(Default)]
struct StderrTail {
    lines: VecDeque<String>,
    bytes: usize,
}
const TAIL_LINES: usize = 20;
impl StderrTail {
    fn push(&mut self, line: &[u8]) {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            return;
        }
        let mut line = line.to_owned();
        if line.len() >= DIAGNOSTIC_BYTES {
            let mut cut = line.len() - (DIAGNOSTIC_BYTES - 1);
            while !line.is_char_boundary(cut) {
                cut += 1;
            }
            line.drain(..cut);
        }
        self.bytes += line.len() + 1;
        self.lines.push_back(line);
        while self.lines.len() > TAIL_LINES || self.bytes > DIAGNOSTIC_BYTES {
            let Some(front) = self.lines.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(front.len() + 1);
        }
    }

    fn render(&self) -> String {
        self.lines.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

async fn read_stderr(bytes: &[u8], tail: &Mutex<StderrTail>) {
    let start = bytes.len().saturating_sub(DIAGNOSTIC_BYTES * 4);
    let mut tail = tail.lock().await;
    for line in bytes[start..].split(|byte| *byte == b'\n') {
        tail.push(line);
    }
}

#[derive(Clone)]
pub(super) struct Config {
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    cwd: Option<String>,
}
impl Config {
    pub fn new(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: &Option<String>,
    ) -> Result<Self> {
        if command.trim().is_empty()
            || command.contains('\0')
            || args.iter().any(|s| s.contains('\0'))
            || env
                .iter()
                .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
            || cwd
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.contains('\0'))
        {
            return Err(McpServerError::Configuration(
                "invalid process configuration",
            ));
        }
        Ok(Self {
            command: command.into(),
            args: args.to_vec(),
            env: env.clone(),
            cwd: cwd.clone(),
        })
    }

    pub async fn spawn(
        &self,
        failure: Arc<StdMutex<Option<String>>>,
        platform: Option<Arc<HostPlatform>>,
    ) -> Result<StdioTransport> {
        let platform = platform.ok_or(McpServerError::Configuration(
            "HostPlatform is not available for MCP stdio",
        ))?;
        let cwd = match &self.cwd {
            Some(cwd) => {
                let path = std::path::PathBuf::from(cwd);
                if path.is_absolute() {
                    path
                } else {
                    std::env::current_dir()
                        .map_err(|error| McpServerError::StartFailed(error.to_string()))?
                        .join(path)
                }
            }
            None => std::env::current_dir()
                .map_err(|error| McpServerError::StartFailed(error.to_string()))?,
        };
        let cwd = cwd.to_string_lossy().into_owned();
        let task_id = format!("mcp-{}", uuid::Uuid::new_v4());
        let request = SpawnRequest {
            task_id: task_id.clone(),
            command: String::new(),
            program: Some(self.command.clone()),
            args: self.args.clone(),
            cwd: cwd.clone(),
            workspace: cwd.clone(),
            roots: Vec::new(),
            grant_read_paths: Vec::new(),
            grant_write_paths: Vec::new(),
            output_dir: cwd,
            timeout_ms: None,
            confine: SpawnConfine::None,
            stdin: SpawnStdin::Pipe,
            stdout: StdoutSink::Pipe,
            stderr: StderrSink::Tail { bytes: 64 * 1024 },
            env: self
                .env
                .iter()
                .map(|(key, value)| (key.clone(), Some(value.clone())))
                .collect(),
            remove_env_prefixes: Vec::new(),
        };
        platform
            .spawn(request, never_cancelled())
            .await
            .map_err(|error| McpServerError::StartFailed(error.to_string()))?;
        Ok(StdioTransport {
            platform,
            task_id,
            buffer: BytesMut::new(),
            decoder: JsonRpcMessageCodec::new_with_max_length(4 * 1024 * 1024),
            stopping: CancellationToken::new(),
            failure,
            tail: Arc::new(Mutex::new(StderrTail::default())),
        })
    }
}

pub(super) struct StdioTransport {
    platform: Arc<HostPlatform>,
    task_id: String,
    buffer: BytesMut,
    decoder: JsonRpcMessageCodec<RxJsonRpcMessage<RoleClient>>,
    stopping: CancellationToken,
    failure: Arc<StdMutex<Option<String>>>,
    tail: Arc<Mutex<StderrTail>>,
}

fn cancelled_fn(token: &CancellationToken) -> dim_agent_capabilities::host::CancelledFn {
    let token = token.clone();
    Arc::new(move || {
        let token = token.clone();
        Box::pin(async move {
            token.cancelled().await;
            Ok(())
        })
    })
}

fn never_cancelled() -> dim_agent_capabilities::host::CancelledFn {
    let token = CancellationToken::new();
    Arc::new(move || {
        let token = token.clone();
        Box::pin(async move {
            token.cancelled().await;
            Ok(())
        })
    })
}

impl StdioTransport {
    fn wait_request(&self) -> WaitRequest {
        WaitRequest {
            task_id: self.task_id.clone(),
            timeout_ms: Some(500),
        }
    }

    async fn closed(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        let status = match self
            .platform
            .wait(self.wait_request(), never_cancelled())
            .await
        {
            Ok(reply) => match reply.status {
                WaitStatus::Running => {
                    "MCP server output closed while it is still running".to_owned()
                }
                WaitStatus::Exited => format!(
                    "MCP server exited (exit status: {})",
                    reply
                        .exit_code
                        .map_or_else(|| "unavailable".to_owned(), |code| code.to_string())
                ),
                WaitStatus::Signaled => format!(
                    "MCP server exited ({})",
                    reply.signal.as_deref().unwrap_or("a signal")
                ),
                WaitStatus::TimedOut => "MCP server timed out".to_owned(),
                WaitStatus::Cancelled => "MCP server was cancelled".to_owned(),
                WaitStatus::Failed => "MCP server failed".to_owned(),
            },
            Err(error) => format!("MCP server status unavailable: {error}"),
        };
        if let Ok(tail) = self
            .platform
            .stderr_tail(StderrTailRequest {
                task_id: self.task_id.clone(),
                limit: None,
            })
            .await
            && let Ok(bytes) = BASE64.decode(tail.data)
        {
            read_stderr(&bytes, &self.tail).await;
        }
        let tail = self.tail.lock().await.render();
        let message = if tail.is_empty() {
            status
        } else {
            let budget = DIAGNOSTIC_BYTES.saturating_sub(status.len() + 1);
            let start = tail.ceil_char_boundary(tail.len().saturating_sub(budget));
            format!("{status}\n{}", &tail[start..])
        };
        *self.failure.lock().unwrap() = Some(message);
        None
    }
}

impl Transport<RoleClient> for StdioTransport {
    type Error = McpServerError;
    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<()>> + Send + 'static {
        let platform = self.platform.clone();
        let task_id = self.task_id.clone();
        let stopping = self.stopping.clone();
        async move {
            tokio::select! {
                biased;
                _ = stopping.cancelled() => Err(McpServerError::Closed),
                result = async {
                    let mut bytes = BytesMut::new();
                    JsonRpcMessageCodec::<TxJsonRpcMessage<RoleClient>>::new()
                        .encode(item, &mut bytes)
                        .map_err(|_| McpServerError::RequestFailed)?;
                    platform
                        .write(ShellWrite {
                            task_id,
                            data: BASE64.encode(&bytes),
                            command: None,
                            job: None,
                        })
                        .await
                        .map_err(|_| McpServerError::RequestFailed)
                } => result,
            }
        }
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        loop {
            match self.decoder.decode(&mut self.buffer) {
                Ok(Some(message)) => return Some(message),
                Ok(None) => {}
                Err(_) => return self.closed().await,
            }
            if self.stopping.is_cancelled() {
                return self.closed().await;
            }
            let reply = match self
                .platform
                .read_output(
                    ReadOutputRequest {
                        task_id: self.task_id.clone(),
                        wait_ms: Some(500),
                        limit: Some(64 * 1024),
                    },
                    cancelled_fn(&self.stopping),
                )
                .await
            {
                Ok(reply) => reply,
                Err(_) => return self.closed().await,
            };
            let bytes = BASE64.decode(reply.data).unwrap_or_default();
            if !bytes.is_empty() {
                self.buffer.extend_from_slice(&bytes);
                continue;
            }
            if reply.eof {
                return self.closed().await;
            }
        }
    }

    async fn close(&mut self) -> Result<()> {
        self.stopping.cancel();
        let task_id = self.task_id.clone();
        let _ = self
            .platform
            .close_stdin(TaskRequest {
                task_id: task_id.clone(),
            })
            .await;
        let exited = self
            .platform
            .wait(
                WaitRequest {
                    task_id: task_id.clone(),
                    timeout_ms: Some(3_000),
                },
                never_cancelled(),
            )
            .await
            .is_ok_and(|reply| reply.status != WaitStatus::Running);
        if !exited {
            let _ = self
                .platform
                .kill(TaskRequest {
                    task_id: task_id.clone(),
                })
                .await;
            let _ = self
                .platform
                .wait(
                    WaitRequest {
                        task_id: task_id.clone(),
                        timeout_ms: Some(1_000),
                    },
                    never_cancelled(),
                )
                .await;
        }
        let _ = self
            .platform
            .settle(TaskRequest {
                task_id: task_id.clone(),
            })
            .await;
        Ok(())
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        if self.stopping.is_cancelled() {
            return;
        }
        self.stopping.cancel();
        let platform = self.platform.clone();
        let task_id = self.task_id.clone();
        tokio::spawn(async move {
            let _ = platform
                .close_stdin(TaskRequest {
                    task_id: task_id.clone(),
                })
                .await;
            let _ = platform
                .wait(
                    WaitRequest {
                        task_id: task_id.clone(),
                        timeout_ms: Some(1_000),
                    },
                    never_cancelled(),
                )
                .await;
            let _ = platform
                .kill(TaskRequest {
                    task_id: task_id.clone(),
                })
                .await;
            let _ = platform
                .wait(
                    WaitRequest {
                        task_id: task_id.clone(),
                        timeout_ms: Some(1_000),
                    },
                    never_cancelled(),
                )
                .await;
            let _ = platform.settle(TaskRequest { task_id }).await;
        });
    }
}
