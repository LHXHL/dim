use super::*;

fn warned(mut receipt: Value) -> Value {
    receipt["warnings"] = json!([
        {"check":"references","message":"A referenced thread is unavailable."},
        {"check":"attachments","message":"An attachment was omitted."}
    ]);
    receipt
}

async fn warnings(h: &mut Harness) {
    for message in [
        "A referenced thread is unavailable.",
        "An attachment was omitted.",
    ] {
        assert_eq!(
            update(h, "notice").await,
            json!({
                "sessionUpdate":"notice","severity":"warning",
                "title":"Message submitted with a warning","description":message
            })
        );
    }
}

#[tokio::test]
async fn only_new_submissions_warn_once_even_with_shared_waiters_and_retries() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "one").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    h.prompt(4, "one").await;
    let event = input(&submit, "input", 9);
    c.ok(&submit, warned(inserted(&submit, event.clone())));
    warnings(&mut h).await;
    c.event("main", event);
    c.event("main", terminal("input", 10, "applied"));
    update(&mut h, "user_message").await;
    for id in [3, 4, 5] {
        if id == 5 {
            h.prompt(id, "one").await;
        }
        let reply = h.frame().await;
        assert_eq!(reply["id"], id);
        assert_eq!(reply["result"]["messageId"], "input");
    }

    h.prompt(6, "lookup").await;
    let lookup = c.call("session.input_lookup").await;
    c.ok(
        &lookup,
        warned(accepted("main", input(&lookup, "old", 2), "released")),
    );
    assert_eq!(h.frame().await["result"]["messageId"], "old");
    h.prompt(7, "race").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    c.ok(
        &submit,
        warned(receipt("main", input(&submit, "other", 3), "released")),
    );
    update(&mut h, "user_message").await;
    assert_eq!(h.frame().await["result"]["messageId"], "other");
    h.finish().await;
}

#[tokio::test]
async fn released_prompts_keep_late_warnings_out_of_replay() {
    let (mut h, mut c) = open(false).await;
    for (id, key) in [(3, "first"), (5, "second")] {
        h.prompt(id, key).await;
        c.unseen().await;
        let submit = c.call("session.submit").await;
        let event = input(&submit, key, id + 6);
        let released = terminal(key, id + 7, "applied");
        c.event("main", event.clone());
        c.event("main", released.clone());
        update(&mut h, "user_message").await;
        assert_eq!(h.frame().await["result"]["messageId"], key);

        let first = begin(&mut h, &mut c, id + 1).await;
        c.ok(&submit, warned(inserted(&submit, event.clone())));
        if id == 3 {
            c.reject(&first, "failed");
            assert_eq!(h.frame().await["error"]["code"], -32001);
        } else {
            c.ok(&first, page(id + 7, json!([event, released])));
            c.directory("main").await;
            update(&mut h, "user_message").await;
            update(&mut h, "replay_complete").await;
            update(&mut h, "state_update").await;
            assert_eq!(h.frame().await["id"], id + 1);
        }
        warnings(&mut h).await;
    }
    let first = begin(&mut h, &mut c, 7).await;
    c.ok(
        &first,
        page(
            12,
            json!([message("second", 11), terminal("second", 12, "applied")]),
        ),
    );
    c.directory("main").await;
    update(&mut h, "user_message").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 7);
    h.finish().await;
}

#[tokio::test]
async fn reopening_a_session_does_not_claim_a_late_submission_warning() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "old").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}))
        .unwrap();
    assert_eq!(h.frame().await["error"]["code"], -32001);
    let first = begin(&mut h, &mut c, 4).await;
    c.ok(&first, page(9, json!([])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 4);
    c.ok(&submit, warned(inserted(&submit, input(&submit, "old", 9))));
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 5);
    h.finish().await;
}
