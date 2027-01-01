use super::session_goal::{
    Model, answer, close, disconnect_proxy, expect_stop, fail, load_via_proxy, native, observer,
    open, waiting_question,
};
use super::*;

fn append_notes(model: &Model, client: &mut dim_client::Client, id: &str, count: usize) {
    for i in 0..count {
        native(
            model,
            client,
            "session.submit",
            id,
            json!({"mode":"append","text":format!("Note {i}")}),
        );
    }
}

fn start_peer(home: &Home) -> Peer {
    let mut peer = Peer::spawn(
        home.command()
            .arg("--model-config")
            .arg(home.0.join("model.json"))
            .arg("acp"),
    );
    peer.initialize();
    peer
}

fn load_all_pages(home: &Home, id: &str) -> (Vec<Value>, Vec<Value>, u64) {
    let mut peer = start_peer(home);
    peer.send(
        2,
        "session/load",
        json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    let cursor = &loaded["result"]["_meta"]["dim/history"];
    let before = cursor["before"]
        .as_u64()
        .unwrap_or_else(|| panic!("{loaded}"));
    let recent = std::mem::take(&mut peer.updates);
    let mut next = before;
    for request in 3.. {
        peer.send(
            request,
            "_lody/session/history/read",
            json!({"sessionId":id,"version":2,"before":next,"through":cursor["through"]}),
        );
        let older = peer.response(request);
        assert_eq!(older["result"]["through"], cursor["through"], "{older}");
        if older["result"]["complete"] == true {
            break;
        }
        let previous = older["result"]["before"].as_u64().unwrap();
        assert!(previous < next);
        next = previous;
    }
    (recent, peer.shutdown(), before)
}

#[test]
fn root_history_replays_a_message_queued_before_the_loaded_page() {
    let home = Home::new();
    let model = Model::new(&home);
    let (mut host, id, question) = waiting_question(&home, &model);
    let mut client = observer(&home, &model, &id);
    let queued = native(
        &model,
        &mut client,
        "session.submit",
        &id,
        json!({"mode":"queue","text":"Queued question"}),
    );
    append_notes(&model, &mut client, &id, 16);
    host.answer(&question, json!({"action":"accept","content":{"q0":"A"}}));
    answer(model.next("Ask me"), "First answer");
    expect_stop(&mut host, 3, "end_turn");
    answer(model.next("Queued question"), "Queued answer");
    native(&model, &mut client, "session.idle", &id, json!({}));
    let (recent, older, before) = load_all_pages(&home, &id);
    let history = native(
        &model,
        &mut client,
        "session.history",
        &id,
        json!({"limit":256}),
    );
    let consumed = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| {
            event["name"] == "consumed" && event["data"]["input_id"] == queued["event"]["id"]
        })
        .expect("the queued input was consumed");
    close(host);
    assert!(consumed["sequence"].as_u64().unwrap() >= before);
    assert!(queued["event"]["sequence"].as_u64().unwrap() < before);
    let latest = replayed_text(&recent);
    assert!(latest.contains(&("agent".into(), "Queued answer".into())));
    let earlier = replayed_text(&older);
    assert!(earlier.contains(&("user".into(), "Ask me".into())));
    assert_eq!(
        latest
            .iter()
            .chain(&earlier)
            .filter(|(kind, text)| kind == "user" && text == "Queued question")
            .count(),
        1,
        "recent {latest:?}, older {earlier:?}"
    );
}

#[test]
fn root_history_announces_a_tool_once_when_its_result_is_on_the_newer_page() {
    let home = Home::new();
    let model = Model::new(&home);
    let (mut host, id, question) = waiting_question(&home, &model);
    let mut client = observer(&home, &model, &id);
    append_notes(&model, &mut client, &id, 16);
    host.answer(&question, json!({"action":"accept","content":{"q0":"A"}}));
    answer(model.next("Ask me"), "Answered");
    expect_stop(&mut host, 3, "end_turn");
    native(&model, &mut client, "session.idle", &id, json!({}));
    let (recent, older, before) = load_all_pages(&home, &id);
    let history = native(
        &model,
        &mut client,
        "session.history",
        &id,
        json!({"limit":256}),
    );
    close(host);
    let events = history["events"].as_array().unwrap();
    let batch = events
        .iter()
        .find(|event| event["name"] == "tool-call" && event["data"]["calls"][0]["id"] == "choice")
        .unwrap();
    let result = events
        .iter()
        .find(|event| {
            event["name"] == "tool-result" && event["data"]["call_event_id"] == batch["id"]
        })
        .unwrap();
    assert!(batch["sequence"].as_u64().unwrap() < before);
    assert!(result["sequence"].as_u64().unwrap() >= before);
    let calls = |frames: &[Value]| {
        frames
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| update["toolCallId"].is_string())
            .cloned()
            .collect::<Vec<_>>()
    };
    let latest = calls(&recent);
    let earlier = calls(&older);
    let completed = latest
        .iter()
        .find(|u| u["status"] == "completed")
        .unwrap_or_else(|| panic!("{latest:?}"));
    let call = latest
        .iter()
        .find(|u| u["sessionUpdate"] == "tool_call" && u["toolCallId"] == completed["toolCallId"])
        .unwrap();
    assert_eq!(call["name"], "ask_user", "{latest:?}");
    assert_eq!(call["rawInput"]["questions"][0]["question"], "Choose");
    assert!(
        earlier
            .iter()
            .all(|u| u["toolCallId"] != completed["toolCallId"]),
        "{earlier:?}"
    );
    assert_eq!(
        latest
            .iter()
            .chain(&earlier)
            .filter(
                |u| u["sessionUpdate"] == "tool_call" && u["toolCallId"] == completed["toolCallId"]
            )
            .count(),
        1,
        "recent {latest:?}, older {earlier:?}"
    );
}

fn reconnect_at_consumption(failed: bool) {
    let home = Home::new();
    let model = Model::new(&home);
    let mut host = start_peer(&home);
    let id = open(&mut host, &home);
    host.send(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"First question"}]}),
    );
    let first = model.next("First question");
    let mut client = observer(&home, &model, &id);
    let proxy = Home::new();
    let (socket, reconnect, daemon) = disconnect_proxy(&home, &proxy, true);
    let mut peer = load_via_proxy(&home, &proxy, &id);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Read in parallel"}]}),
    );
    let deadline = Instant::now() + PATIENCE;
    let input = loop {
        assert!(Instant::now() < deadline, "prompt was never queued");
        let pending = native(&model, &mut client, "session.input.pending", &id, json!({}));
        if let Some(queued) = pending["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["mode"] == "queue")
        {
            break queued["inputId"].clone();
        }
    };
    native(
        &model,
        &mut client,
        "session.rename",
        &id,
        json!({"title":"Before disconnect"}),
    );
    peer.wait_update("accepted before disconnect", &|f| {
        f["params"]["update"]["title"] == "Before disconnect"
    });
    socket
        .recv_timeout(PATIENCE)
        .unwrap()
        .shutdown(Shutdown::Both)
        .unwrap();
    answer(first, "First answer");
    expect_stop(&mut host, 3, "end_turn");
    let calls: Vec<_> = (0..62)
        .map(|i| {
            json!({
                "index":i,"id":format!("read-{i}"),"type":"function",
                "function":{"name":"read","arguments":json!({"path":"config.json"}).to_string()}
            })
        })
        .collect();
    model
        .next("Read in parallel")
        .send(
            model_frame(json!({"role":"assistant","tool_calls":calls}), Value::Null)
                + &model_frame(json!({}), json!("tool_calls")),
        )
        .unwrap();
    let last_tool_completed = |f: &Value| {
        let update = &f["params"]["update"];
        update["status"] == "completed"
            && update["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("read-61"))
    };
    host.wait_update("live tools", &last_tool_completed);
    let running = model.next("Read in parallel");
    let page = native(
        &model,
        &mut client,
        "session.history.display",
        &id,
        json!({"tail":true,"transcript":true,"entries":16,"limit":128}),
    );
    let items = page["items"].as_array().unwrap();
    let names: Vec<_> = items
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(items.len(), 128, "{names:?}");
    assert_eq!(items[0]["type"], "input");
    assert_eq!(items[0]["name"], "consumed", "{names:?}");
    assert_eq!(items[0]["data"]["input_id"], input);
    let turn = native(
        &model,
        &mut client,
        "session.turn.get",
        &id,
        json!({"inputId":input,"through":page["through"]}),
    );
    assert_eq!(turn["turn"]["ended"], false, "{turn}");
    let start = turn["turn"]["sequence"].as_u64().unwrap();
    let consumed = items[0]["sequence"].as_u64().unwrap();
    assert!(start < consumed);
    assert_eq!(names.iter().filter(|name| **name == "tool-use").count(), 62);
    assert_eq!(
        names
            .iter()
            .filter(|name| **name == "tool-use-start")
            .count(),
        62
    );
    assert!(names.ends_with(&["model-output-end", "tool-call", "tool-result"]));
    reconnect.send(()).unwrap();
    peer.wait_update("replayed tools", &last_tool_completed);
    if failed {
        fail(running, "Parallel read refused");
    } else {
        answer(running, "Read complete");
    }
    let reply = response_within(&mut peer, 3, PATIENCE);
    close(peer);
    daemon.join().unwrap();
    close(host);
    if failed {
        assert_eq!(reply["error"]["data"]["code"], "turn_failed", "{reply}");
    } else {
        assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    }
}

#[test]
fn reconnect_at_consumption_answers_a_completed_turn() {
    reconnect_at_consumption(false);
}

#[test]
fn reconnect_at_consumption_answers_a_failed_turn() {
    reconnect_at_consumption(true);
}

#[test]
fn static_read_keeps_its_original_view_when_a_queued_message_is_rewritten() {
    let home = Home::new();
    let model = Model::new(&home);
    let (mut host, id, question) = waiting_question(&home, &model);
    let mut client = observer(&home, &model, &id);
    let queued = native(
        &model,
        &mut client,
        "session.submit",
        &id,
        json!({"mode":"queue","text":"Original question"}),
    );
    let proxy = Home::new();
    let session = id.clone();
    let daemon = proxy.daemon(move |wire| {
        const METHOD: &str = "session.history.static";
        let mut features = METHODS.to_vec();
        features.push(METHOD);
        wire.hello(&features);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let page = |client: &mut dim_client::Client, params: Value| -> Value {
            runtime.block_on(client.typed(METHOD, params)).unwrap()
        };
        let before = wire.read(METHOD);
        let mut params = before["params"].clone();
        params["limit"] = json!(1);
        let start = page(&mut client, params);
        assert_eq!(start["done"], false);
        let mut original = start.clone();
        let full = page(&mut client, json!({
            "sessionId":session,"branchId":start["branchId"],"display":true,
            "after":0,"through":start["through"]
        }));
        assert_eq!(full["through"], start["through"]);
        for field in ["events", "nextAfter", "done"] {
            original[field] = full[field].clone();
        }
        assert_eq!(original["done"], true);
        wire.reply(&before, original.clone());

        let during = wire.read(METHOD);
        assert_eq!(during["params"], before["params"]);
        let after_first = start["nextAfter"].as_u64().unwrap();
        wire.reply(&during, start);
        let next = wire.read(METHOD);
        assert_eq!(next["params"]["after"], after_first);
        assert_eq!(next["params"]["through"], original["through"]);
        let edit = native(&model, &mut client, "session.input.update", &session,
            json!({"inputId":queued["event"]["id"],"user":{"content":[{"type":"text","text":"Edited question"}]}}));
        assert_eq!(edit["status"], "updated", "{edit}");
        host.answer(&question, json!({"action":"accept","content":{"q0":"A"}}));
        answer(model.next("Ask me"), "First answer");
        expect_stop(&mut host, 3, "end_turn");
        answer(model.next("Edited question"), "Edited answer");
        native(&model, &mut client, "session.idle", &session, json!({}));
        let rest = page(&mut client, next["params"].clone());
        assert_eq!(rest["done"], true);
        assert_eq!(rest["through"], original["through"]);
        assert!(rest["events"].to_string().contains("Original question"));
        let expected = original["events"].as_array().unwrap().iter()
            .filter(|event| event["sequence"].as_u64().unwrap() > after_first)
            .collect::<Vec<_>>();
        assert_eq!(rest["events"], json!(expected));
        wire.reply(&next, rest);
        let after = wire.read(METHOD);
        wire.reply(&after, page(&mut client, after["params"].clone()));
        close(host);
        detached_eof(wire);
    });
    let mut peer = Peer::start(&proxy);
    peer.send(1,"initialize",json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"sessionHistory":{"version":1}}}}}));
    assert!(peer.response(1)["result"].is_object());
    let mut read = |request| {
        peer.send(
            request,
            "_lody/session/history/read",
            json!({"sessionId":id}),
        );
        assert_eq!(peer.response(request)["result"], json!({}));
        std::mem::take(&mut peer.updates)
    };
    let original = read(2);
    assert!(!original.is_empty());
    assert_eq!(read(3), original);
    let edited = replayed_text(&read(4));
    assert!(edited.iter().any(|(_, text)| text == "Edited question"));
    assert!(!edited.iter().any(|(_, text)| text == "Original question"));
    peer.close();
    daemon.join().unwrap();
}
