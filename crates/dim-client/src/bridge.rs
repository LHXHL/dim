use crate::{Error, Result};
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    task::JoinHandle,
};

const READY_TIMEOUT: Duration = Duration::from_secs(5);
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const TAIL_BYTES: usize = 2048;

pub(crate) struct Bridge {
    child: Child,
    tail: Arc<Mutex<Tail>>,
    drain: Option<JoinHandle<()>>,
}
impl Bridge {
    pub(crate) async fn connect(
        mut command: Command,
    ) -> io::Result<(ChildStdout, ChildStdin, Self)> {
        #[cfg(windows)]
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let mut stderr = BufReader::new(child.stderr.take().expect("piped bridge stderr"));
        let mut line = String::new();
        tokio::time::timeout(READY_TIMEOUT, stderr.read_line(&mut line))
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "Pipe authentication timed out")
            })??;
        #[derive(serde::Deserialize)]
        struct Ready {
            status: String,
            code: Option<String>,
        }
        let ready: Ready = serde_json::from_str(&line).map_err(|_| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Invalid authenticated pipe bridge response",
            )
        })?;
        if ready.status != "ready" {
            return Err(io::Error::new(
                if ready.code.as_deref() == Some("ENOENT") {
                    io::ErrorKind::NotFound
                } else {
                    io::ErrorKind::PermissionDenied
                },
                "Authenticated pipe connection failed",
            ));
        }
        let stdout = child.stdout.take().expect("piped bridge stdout");
        let stdin = child.stdin.take().expect("piped bridge stdin");
        let tail = Arc::new(Mutex::new(Tail::default()));
        let sink = tail.clone();
        let drain = tokio::spawn(async move {
            let mut chunk = [0u8; 512];
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => sink.lock().expect("bridge stderr").push(&chunk[..read]),
                }
            }
        });
        Ok((
            stdout,
            stdin,
            Self {
                child,
                tail,
                drain: Some(drain),
            },
        ))
    }

    pub(crate) async fn close_error(&mut self, error: Error) -> Error {
        let (status, timed_out) = match tokio::time::timeout(EXIT_TIMEOUT, self.child.wait()).await
        {
            Ok(Ok(status)) => {
                if let Some(drain) = self.drain.take() {
                    let _ = tokio::time::timeout(DRAIN_TIMEOUT, drain).await;
                }
                (Some(status), false)
            }
            Ok(Err(_)) => (None, false),
            Err(_) => {
                let _ = self.child.start_kill();
                (None, true)
            }
        };
        let tail = self.tail_text();
        if status.is_none_or(|status| status.success()) && tail.is_empty() && !timed_out {
            return error;
        }
        let mut detail = match status {
            Some(status) => format!("pipe bridge {status}"),
            None if timed_out => {
                format!("pipe bridge did not exit within {EXIT_TIMEOUT:?}")
            }
            None => "pipe bridge exit status unavailable".to_owned(),
        };
        if !tail.is_empty() {
            detail.push_str("; bridge stderr: ");
            detail.push_str(&tail);
        }
        Box::new(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("{error} [{detail}]"),
        ))
    }

    pub(crate) async fn wait_closed(&mut self) -> Result<()> {
        let status = match tokio::time::timeout(EXIT_TIMEOUT, self.child.wait()).await {
            Ok(Ok(status)) => status,
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => {
                let _ = self.child.start_kill();
                return Err(format!(
                    "Daemon transport bridge did not exit within {EXIT_TIMEOUT:?}"
                )
                .into());
            }
        };
        if let Some(drain) = self.drain.take() {
            let _ = tokio::time::timeout(DRAIN_TIMEOUT, drain).await;
        }
        if status.success() {
            return Ok(());
        }
        let tail = self.tail_text();
        let mut message = format!("Daemon transport bridge did not close successfully ({status})");
        if !tail.is_empty() {
            message.push_str("; bridge stderr: ");
            message.push_str(&tail);
        }
        Err(message.into())
    }

    fn tail_text(&self) -> String {
        let tail = self.tail.lock().expect("bridge stderr");
        single_line(&String::from_utf8_lossy(&tail.bytes))
    }
}

#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
}
impl Tail {
    fn push(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
        if self.bytes.len() > TAIL_BYTES {
            let mut start = self.bytes.len() - TAIL_BYTES;
            while start < self.bytes.len() && self.bytes[start] & 0b1100_0000 == 0b1000_0000 {
                start += 1;
            }
            self.bytes.drain(..start);
        }
    }
}

fn single_line(text: &str) -> String {
    text.chars()
        .filter_map(|ch| match ch {
            '\n' | '\r' | '\t' => Some(' '),
            ch if !ch.is_control() => Some(ch),
            _ => None,
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn command(script: &str) -> Command {
        #[cfg(unix)]
        {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            command
        }
        #[cfg(windows)]
        {
            let mut command = Command::new("cmd");
            command.raw_arg("/C").raw_arg(script);
            command
        }
    }

    fn closed() -> Error {
        io::Error::new(io::ErrorKind::UnexpectedEof, "App Server connection closed").into()
    }

    #[tokio::test]
    async fn a_clean_bridge_keeps_the_closed_message_unchanged() {
        #[cfg(unix)]
        let script = r#"printf '{"status":"ready"}\n' >&2"#;
        #[cfg(windows)]
        let script = r#"echo {"status":"ready"} 1>&2"#;
        let (_, _, mut bridge) = Bridge::connect(command(script))
            .await
            .expect("a ready bridge");
        bridge.wait_closed().await.expect("a clean bridge");
        assert_eq!(
            bridge.close_error(closed()).await.to_string(),
            "App Server connection closed"
        );
    }

    #[tokio::test]
    async fn an_abnormal_bridge_exit_adds_its_status_and_stderr_tail() {
        #[cfg(unix)]
        let script =
            r#"printf '{"status":"ready"}\n' >&2; printf 'bridge panicked\n' >&2; exit 101"#;
        #[cfg(windows)]
        let script = r#"echo {"status":"ready"} 1>&2 & echo bridge panicked 1>&2 & exit /b 101"#;
        let (_, _, mut bridge) = Bridge::connect(command(script))
            .await
            .expect("a ready bridge");
        let described = bridge.close_error(closed()).await.to_string();
        assert!(
            described.starts_with("App Server connection closed"),
            "{described}"
        );
        assert!(described.contains("101"), "{described}");
        assert!(described.contains("bridge panicked"), "{described}");
    }

    #[tokio::test]
    async fn a_nonzero_bridge_exit_is_reported_without_a_panic_line() {
        #[cfg(unix)]
        let script = r#"printf '{"status":"ready"}\n' >&2; exit 2"#;
        #[cfg(windows)]
        let script = r#"echo {"status":"ready"} 1>&2 & exit /b 2"#;
        let (_, _, mut bridge) = Bridge::connect(command(script))
            .await
            .expect("a ready bridge");
        let described = bridge.close_error(closed()).await.to_string();
        assert!(
            described.starts_with("App Server connection closed"),
            "{described}"
        );
        assert!(described.contains("exit"), "{described}");
        assert!(described.contains("2"), "{described}");
    }

    #[tokio::test]
    async fn a_bridge_that_keeps_running_is_abandoned_after_a_bounded_wait() {
        #[cfg(unix)]
        let script = r#"printf '{"status":"ready"}\n' >&2; exec 1>&-; exec sleep 30"#;
        #[cfg(windows)]
        let script = r#"echo {"status":"ready"} 1>&2 & ping -n 6 127.0.0.1 >nul"#;
        let (_, _, mut bridge) = Bridge::connect(command(script))
            .await
            .expect("a ready bridge");
        let started = Instant::now();
        let described = bridge.close_error(closed()).await.to_string();
        assert!(started.elapsed() < EXIT_TIMEOUT + Duration::from_secs(5));
        assert!(described.contains("did not exit"), "{described}");
    }

    #[test]
    fn the_stderr_tail_keeps_the_last_bytes_on_one_line() {
        let mut tail = Tail::default();
        tail.push(b"first\nsecond\t");
        tail.push(&[b'x'; TAIL_BYTES]);
        let text = single_line(&String::from_utf8_lossy(&tail.bytes));
        assert_eq!(tail.bytes.len(), TAIL_BYTES);
        assert!(!text.contains('\n') && !text.contains('\t'));
        assert!(text.ends_with('x'));
    }
}
