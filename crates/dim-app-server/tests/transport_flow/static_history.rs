use super::*;
use crate::sessions::idle_unload::Loads;
use std::path::PathBuf;

const STATIC: &str = "session.history.static";

async fn start(store: &Store, loads: &Loads, postgres: Option<PathBuf>) -> (RunningServer, Client) {
    let (server, _) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(store.0.clone()),
            session_postgres_url_file: postgres,
            idle_unload_after: Duration::from_millis(300),
            ..Default::default()
        },
        |builder| {
            dim_agent_attachments::install(builder);
            loads.install(builder);
        },
    )
    .await;
    let client = Client::new_version(&server, false, 4).await;
    assert!(client.features.as_array().unwrap().contains(&json!(STATIC)));
    (server, client)
}

async fn read(client: &mut Client, method: &str, params: Value) -> Value {
    let mut reply = client.rpc(method, params).await;
    assert_ok(&reply);
    reply["result"].take()
}

async fn pages(
    client: &mut Client,
    id: &str,
    chain: &Value,
    display: bool,
    live: bool,
) -> Vec<Value> {
    let mut output = Vec::new();
    for segment in chain.as_array().unwrap() {
        let mut after = 0;
        loop {
            let mut params = json!({"sessionId": id, "branchId": segment["branchId"],
                "through": segment["through"], "after": after, "limit": 3});
            let method = if !live {
                params["display"] = json!(display);
                STATIC
            } else if display {
                "session.history.display"
            } else {
                "session.history"
            };
            let mut page = read(client, method, params).await;
            if !live {
                assert_eq!(page["branchId"], segment["branchId"]);
                page.as_object_mut().unwrap().remove("branchId");
            } else if display {
                page["events"] = page.as_object_mut().unwrap().remove("items").unwrap();
            }
            assert_eq!(page["through"], segment["through"]);
            let next = page["nextAfter"].as_u64().unwrap();
            let done = page["done"].as_bool().unwrap();
            assert_eq!(done, page["nextAfter"] == segment["through"]);
            output.push(page);
            if done {
                break;
            }
            assert!(next > after);
            after = next;
        }
    }
    output
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn static_history_matches_loaded_pages_across_restart_and_default_change() {
    round_trip(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_static_history_matches_loaded_pages_across_restart_and_default_change() {
    round_trip(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

async fn round_trip(postgres: Option<PathBuf>) {
    let store = Store::new();
    let loads = Loads::default();
    let (server, mut client) = start(&store, &loads, postgres.clone()).await;
    let created = read(&mut client, "session.create", create_with_branch()).await;
    let id = created["sessionId"].as_str().unwrap();
    let target = json!({"sessionId":id});
    read(&mut client, "session.attach", target.clone()).await;
    let image = import_image(&mut client, id).await;
    let file = json!({"sessionId":id,"fileId":image["fileId"],"offset":0});
    let bytes = read(&mut client, "attachment.read", file.clone()).await;
    assert!(!bytes["data"].as_str().unwrap().is_empty());
    submit_blocks(
        &mut client,
        id,
        "main",
        vec![json!({"type":"image","source":image})],
    )
    .await;
    settle(&mut client, id, "main").await;
    let cut = through(&mut client, id, "main").await;
    let child = open_line_at(&mut client, id, "main", cut, "child").await;
    settle(&mut client, id, &child).await;
    let child_cut = through(&mut client, id, &child).await;
    let leaf = open_line_at(&mut client, id, &child, child_cut, "leaf").await;
    settle(&mut client, id, &leaf).await;
    read(
        &mut client,
        "session.branch_set_default",
        json!({"sessionId":id,"branchId":leaf}),
    )
    .await;
    settle(&mut client, id, &leaf).await;
    let head = through(&mut client, id, &leaf).await;
    let chain = json!([
        {"branchId":"main","through":cut},
        {"branchId":child,"through":child_cut},
        {"branchId":leaf,"through":head}
    ]);
    let first = json!({"sessionId":id,"limit":3});
    let start_page = read(&mut client, STATIC, first.clone()).await;
    assert_eq!(start_page["chain"], chain);
    assert_eq!(start_page["defaultBranchId"], leaf);
    assert_eq!(start_page["branchId"], "main");
    assert_eq!(
        start_page["cwd"],
        json!(std::env::temp_dir().canonicalize().unwrap())
    );
    let native = pages(&mut client, id, &chain, false, true).await;
    let display = pages(&mut client, id, &chain, true, true).await;
    assert_eq!(start_page["events"], native[0]["events"]);
    assert_eq!(start_page["nextAfter"], native[0]["nextAfter"]);
    read(&mut client, "session.detach", target.clone()).await;
    settle(&mut client, id, &leaf).await;
    let detached = through(&mut client, id, &leaf).await;
    let mut detached_page = start_page.clone();
    detached_page["chain"][2]["through"] = json!(detached);
    loads.released(id).await;
    let baseline = loads.of(id);
    read(&mut client, "session.archive", target.clone()).await;
    assert_eq!(
        read(&mut client, STATIC, first.clone()).await,
        detached_page
    );
    assert_eq!(pages(&mut client, id, &chain, false, false).await, native);
    assert_eq!(
        read(&mut client, "attachment.read", file.clone()).await,
        bytes
    );
    assert_eq!(loads.of(id), baseline);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client) = start(&store, &loads, postgres).await;
    assert_eq!(pages(&mut client, id, &chain, false, false).await, native);
    assert_eq!(pages(&mut client, id, &chain, true, false).await, display);
    assert_eq!(read(&mut client, STATIC, first).await, detached_page);
    assert_eq!(read(&mut client, "attachment.read", file).await, bytes);
    assert_eq!(loads.of(id), baseline);
    assert!(!server.has_session_slot(id));
    for bad in [
        json!({"after":0}),
        json!({"through":1}),
        json!({"branchId":"main"}),
        json!({"before":1}),
        json!({"limit":0}),
        json!({"branchId":"main","after":2,"through":1}),
        json!({"branchId":"main","after":0,"through":999999}),
    ] {
        let mut request = bad;
        request["sessionId"] = json!(id);
        let reply = client.rpc(STATIC, request).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
    }
    assert_eq!(loads.of(id), baseline);
    read(&mut client, "session.unarchive", target.clone()).await;
    read(&mut client, "session.attach", target.clone()).await;
    read(
        &mut client,
        "session.branch_set_default",
        json!({"sessionId":id,"branchId":"main"}),
    )
    .await;
    turn_on(&mut client, id, "main", "new turn").await;
    assert_eq!(pages(&mut client, id, &chain, false, false).await, native);
    read(&mut client, "session.detach", target.clone()).await;
    loads.released(id).await;
    assert_eq!(pages(&mut client, id, &chain, true, false).await, display);
    let mut other = Client::new_version(&server, false, 4).await;
    let last = json!({"sessionId":id,"branchId":leaf,"after":0,"through":head});
    let expected = read(&mut client, STATIC, last.clone()).await;
    let (page, deleted) = tokio::join!(
        client.rpc(STATIC, last.clone()),
        other.rpc("session.delete", target)
    );
    assert_ok(&deleted);
    if page.get("error").is_none() {
        assert_eq!(page["result"], expected);
    } else {
        assert_eq!(
            page["error"]["data"]["appError"], "session_closed",
            "{page}"
        );
    }
    let missing = client.rpc(STATIC, last).await;
    assert_eq!(
        missing["error"]["data"]["appError"], "session_closed",
        "{missing}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stored_copies_keep_their_own_history_and_files_after_source_deletion() {
    copies(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_stored_copies_keep_their_own_history_and_files_after_source_deletion() {
    copies(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

async fn copies(postgres: Option<PathBuf>) {
    let store = Store::new();
    let loads = Loads::default();
    let (server, mut client) = start(&store, &loads, postgres).await;
    let id = deletion::session(&mut client).await;
    deletion::turn(&mut client, &id, "portable input").await;
    let export = read(&mut client, "session.export", json!({"sessionId":id})).await;
    let imported = read(
        &mut client,
        "session.import",
        json!({"cwd":std::env::temp_dir(),"archive":export["archive"]}),
    )
    .await;
    let imported_id = imported["sessionId"].as_str().unwrap();
    let local = import_image(&mut client, imported_id).await;
    submit_blocks(
        &mut client,
        imported_id,
        "main",
        vec![json!({"type":"image","source":local})],
    )
    .await;
    settle(&mut client, imported_id, "main").await;
    let image = import_image(&mut client, &id).await;
    let foreign = deletion::session(&mut client).await;
    let file = |session: &str| json!({"sessionId":session,"fileId":image["fileId"],"offset":0});
    let bytes = read(&mut client, "attachment.read", file(&id)).await;
    submit_blocks(
        &mut client,
        &id,
        "main",
        vec![json!({"type":"image","source":image})],
    )
    .await;
    settle(&mut client, &id, "main").await;
    let at = through(&mut client, &id, "main").await;
    let forked = read(&mut client, "session.fork", json!({"sessionId":id,"at":at})).await;
    read(&mut client, "session.delete", json!({"sessionId":id})).await;
    loads.released(&foreign).await;
    let before = loads.of(&foreign);
    assert!(
        client
            .rpc("attachment.read", file(&foreign))
            .await
            .get("error")
            .is_some()
    );
    assert_eq!(loads.of(&foreign), before);
    for copy in [forked, imported] {
        let copied = copy["sessionId"].as_str().unwrap();
        loads.released(copied).await;
        let before = loads.of(copied);
        let page = read(&mut client, STATIC, json!({"sessionId":copied})).await;
        let events = page["events"].as_array().unwrap();
        assert!(
            events
                .iter()
                .any(|event| event["data"]["user"]["content"][0]["text"] == "portable input")
        );
        let source = events
            .iter()
            .find_map(|event| event["data"]["user"]["content"][0]["source"]["fileId"].as_str())
            .expect("copied image");
        let data = read(
            &mut client,
            "attachment.read",
            json!({"sessionId":copied,"fileId":source,"offset":0}),
        )
        .await;
        assert_eq!(data, bytes);
        assert_eq!(loads.of(copied), before);
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn static_limits_match_forward_history_on_first_and_later_pages() {
    let store = Store::new();
    let loads = Loads::default();
    let (server, mut client) = start(&store, &loads, None).await;
    let created = read(&mut client, "session.create", create_with_branch()).await;
    let id = created["sessionId"].as_str().unwrap();
    turn_on(&mut client, id, "main", "page limits").await;
    loads.released(id).await;
    let before = loads.of(id);
    let first = read(&mut client, STATIC, json!({"sessionId":id,"limit":1})).await;
    let cursor = first["nextAfter"].as_u64().unwrap();
    assert!(cursor > 0 && cursor < first["through"].as_u64().unwrap());
    let mut stored = Vec::new();
    for limit in [257, 4096] {
        for display in [false, true] {
            for after in [0, cursor] {
                let mut params = json!({"sessionId":id,"limit":limit,"display":display});
                if after != 0 {
                    params["branchId"] = first["branchId"].clone();
                    params["through"] = first["through"].clone();
                    params["after"] = json!(after);
                }
                let page = read(&mut client, STATIC, params).await;
                stored.push((limit, display, after, page));
            }
        }
    }
    assert_eq!(loads.of(id), before);
    for (limit, display, after, page) in stored {
        let (method, field) = if display {
            ("session.history.display", "items")
        } else {
            ("session.history", "events")
        };
        let expected = read(
            &mut client,
            method,
            json!({"sessionId":id,"branchId":"main",
            "through":first["through"],"after":after,"limit":limit}),
        )
        .await;
        assert_eq!(page["events"], expected[field]);
        for key in ["through", "nextAfter", "done"] {
            assert_eq!(page[key], expected[key]);
        }
    }
    server.shutdown();
    server.join().await.unwrap();
}
