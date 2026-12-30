use super::*;
use crate::{
    deletion::Store,
    fork::{attachment_server, import_image, settle, submit_blocks},
};
use dim_app_server::storage::ReadGapGuard;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_image_read_survives_external_close() {
    read_during_removal("session.close", ReadStage::BeforeDispatch).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_image_read_survives_external_delete() {
    read_during_removal("session.delete", ReadStage::BeforeDispatch).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_image_read_in_storage_survives_external_close() {
    read_during_removal("session.close", ReadStage::InStorage).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_image_read_in_storage_survives_external_delete() {
    read_during_removal("session.delete", ReadStage::InStorage).await;
}

enum ReadStage {
    BeforeDispatch,
    InStorage,
}

async fn read_during_removal(method: &str, stage: ReadStage) {
    let store = Store::new();
    let (server, _) = attachment_server(&store).await;
    let dir = private_temp_dir("acp-image-");
    let endpoint = dir.path().join("relay");
    let listener = Arc::new(UnixListener::bind(&endpoint).unwrap());
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut relay = Relay::listen(&server, dir, listener, false);
    let mut peer = Peer::connect_to(endpoint, None).await;
    let init = peer
        .ok(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await;
    assert_eq!(init["protocolVersion"], 1);
    let params = json!({"cwd":store.0,"mcpServers":[]});
    let first = peer.ok("session/new", params.clone()).await;
    let other = peer.ok("session/new", params).await;
    let id = first["sessionId"].as_str().unwrap();
    assert_ne!(other["sessionId"], id);
    let probe =
        json!({"sessionId":other["sessionId"],"prompt":[{"type":"text","text":"still here"}]});
    assert_eq!(
        peer.ok("session/prompt", probe.clone()).await["stopReason"],
        "end_turn"
    );
    let mut native = Client::new_version(&server, false, 4).await;
    let image = import_image(&mut native, id).await;
    let (input, _) = submit_blocks(
        &mut native,
        id,
        "main",
        vec![
            json!({"type":"image","source":image}),
            json!({"type":"text","text":"after image"}),
        ],
    )
    .await;
    let (read, resume) = relay.next("attachment.read").await;
    assert_eq!(read["sessionId"], id);
    assert_eq!(read["fileId"], image["fileId"]);
    assert_eq!(read["offset"], 0);
    settle(&mut native, id, "main").await;
    let held = match stage {
        ReadStage::BeforeDispatch => Some(resume),
        ReadStage::InStorage => {
            let (_guard, entered) =
                ReadGapGuard::hold_until_cancelled(read["fileId"].as_str().unwrap());
            resume.send(()).unwrap();
            settled("attachment read reached storage", entered)
                .await
                .unwrap();
            None
        }
    };
    let prompt = peer.send("session/prompt", probe).await;
    let removed = native.rpc(method, json!({"sessionId":id})).await;
    assert_ok(&removed);
    if method == "session.delete" {
        assert_eq!(removed["result"]["deleted"], true, "{removed}");
    }
    if let Some(resume) = held {
        resume.send(()).unwrap();
    }
    let reply = peer.reply(prompt).await;
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    let chunks: Vec<_> = peer
        .updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "user_message_chunk" && u["messageId"] == input)
        .map(|u| u["content"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        chunks,
        [
            "[Image omitted: the stored file could not be read.]",
            "after image"
        ]
    );
    peer.finish().await;
    relay.forward.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}
