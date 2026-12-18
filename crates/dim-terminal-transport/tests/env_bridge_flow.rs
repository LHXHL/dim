#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::{io, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;

#[tokio::test]
async fn open_env_relays_private_env_socket_and_rejects_when_disabled() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let ready = temp.path().join("ready");
    let target_rpc = temp.path().join("server.sock");
    let target_env = target_rpc.with_extension("env");
    let proxy_rpc = temp.path().join("proxy.sock");
    let proxy_env = proxy_rpc.with_extension("env");

    let (target_in, proxy_out) = io::pipe().unwrap();
    let (proxy_in, target_out) = io::pipe().unwrap();
    let binary = env!("CARGO_BIN_EXE_dim-terminal-transport");
    let mut target_host = Command::new(binary)
        .args(["serve"])
        .arg(&target_rpc)
        .stdin(target_in)
        .stdout(target_out)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut proxy_host = Command::new(binary)
        .args(["connect"])
        .arg(&proxy_rpc)
        .arg(&ready)
        .stdin(proxy_in)
        .stdout(proxy_out)
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    tokio::time::timeout(Duration::from_secs(15), async {
        while !ready.is_file() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let mut refused = UnixStream::connect(&proxy_env).await.unwrap();
        let mut buf = [0u8; 16];
        let n = refused.read(&mut buf).await.unwrap();
        assert_eq!(n, 0, "disabled env-bridge socket must close stream cleanly");

        let env_listener = UnixListener::bind(&target_env).unwrap();
        std::fs::set_permissions(&target_env, std::fs::Permissions::from_mode(0o600)).unwrap();

        let mut client = UnixStream::connect(&proxy_env).await.unwrap();
        let (mut server, _) = env_listener.accept().await.unwrap();

        client.write_all(b"ping-env").await.unwrap();
        let mut received = [0u8; 8];
        server.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"ping-env");

        server.write_all(b"pong-env").await.unwrap();
        drop(server);
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).await.unwrap();
        assert_eq!(reply, b"pong-env");
    })
    .await
    .expect("openEnv bridge flow timed out");

    let _ = proxy_host.kill().await;
    let _ = target_host.kill().await;
}
