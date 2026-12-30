use super::session_goal::{Model, answer, close, expect_stop, native, observer, waiting_question};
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
