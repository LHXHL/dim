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
        h.request(id + 10, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], id + 10);
        if id == 3 {
            c.reject(&first, "failed");
            assert_eq!(h.frame().await["error"]["code"], -32001);
        } else {
            c.ok(&first, page(id + 7, json!([event, released])));
            c.directory("main").await;
            update(&mut h, "user_message").await;
            update(&mut h, "replay_complete").await;
        }
        warnings(&mut h).await;
        if id == 5 {
            update(&mut h, "state_update").await;
            assert_eq!(h.frame().await["id"], id + 1);
        }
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

fn step(seq: u64, name: &str, mut data: Value) -> Value {
    data["turn_id"] = json!("turn");
    data["request_id"] = json!("request");
    json!({"id":format!("step-{seq}"),"sequence":seq,"create_at":1,"type":"step","name":name,"data":data})
}

fn tool_events() -> Vec<Value> {
    let read = json!({"id":"a","name":"read","input":{"path":"notes","offset":2}});
    let mcp = json!({"id":"b","name":"mcp_opaque","input":{},"mcp":{
        "serverId":"temporary:aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:docs","toolName":"find/item"
    }});
    let write = json!({"id":"c","name":"write","input":{"path":"new","content":"created"}});
    let start = json!({"call_event_id":"step-11","call_id":"a"});
    vec![
        step(9, "tool-use-start", json!({"call_id":"a","name":"read"})),
        step(10, "tool-use", json!({"call":read})),
        step(11, "tool-call", json!({"calls":[read,mcp,write]})),
        step(12, "tool-start", start.clone()),
        step(
            13,
            "tool-completed",
            json!({"call_event_id":"step-11","call_id":"a","result":{"content":"early"}}),
        ),
        step(
            14,
            "tool-result",
            json!({"call_event_id":"step-11","results":[
                {"call_id":"a","result":{"content":"read failed","isError":true,"structuredContent":{"private":"hidden"}}},
                {"call_id":"b","result":{"content":[{"type":"text","text":"match"},{"type":"image","source":{
                    "type":"base64","mediaType":"image/png","data":"AQID"
                }}]}},
                {"call_id":"c","result":{"content":"written","structuredContent":{"diff":"--- /dev/null\n"}}},
                {"call_id":"orphan","result":{"content":"unknown"}}
            ]}),
        ),
        step(15, "tool-start", start),
        step(16, "tool-use", json!({"call":read})),
        step(
            17,
            "tool-completed",
            json!({"call_event_id":"step-11","call_id":"a","result":{"content":"late"}}),
        ),
    ]
}

fn completed_write(seq: u64, bytes: usize) -> [Value; 2] {
    completed_call(
        seq,
        "write",
        json!({"path":"out","content":"x".repeat(bytes)}),
        json!({"content":"written"}),
    )
}

fn completed_call(seq: u64, name: &str, input: Value, result: Value) -> [Value; 2] {
    let id = format!("{name}-{seq}");
    [
        step(
            seq,
            "tool-call",
            json!({"calls":[{"id":id,"name":name,"input":input}]}),
        ),
        step(
            seq + 1,
            "tool-result",
            json!({"call_event_id":format!("step-{seq}"),
            "results":[{"call_id":id,"result":result}]}),
        ),
    ]
}

async fn resume_with_finished_writes(count: u64) -> (Harness, Controls) {
    let (mut h, mut c) = initialized().await;
    h.request(
        2,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    let through = 1 + 2 * count;
    c.answer("session.attach", json!({"sequence":through}))
        .await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":through,
        "turn":{"sequence":1,"turnId":"turn","ended":false}}),
    )
    .await;
    for seq in (2..through).step_by(2) {
        let [call, mut result] = completed_write(seq, 1024);
        result["data"]["results"][0]["result"]["content"] = json!([{
            "type":"image","source":{"type":"base64","mediaType":"image/png","data":"AQID".repeat(32768)}
        }]);
        c.answer(
            "session.history",
            json!({"events":[call,result],"nextAfter":seq+1,
            "through":through,"done":seq+1==through}),
        )
        .await;
    }
    c.directory("main").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    assert_eq!(h.frame().await["id"], 2);
    (h, c)
}

#[tokio::test]
async fn close_after_resume_does_not_publish_unseen_results() {
    let (mut h, mut c) = resume_with_finished_writes(1).await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.close_alone().await;
    let idle = update(&mut h, "state_update").await;
    assert_eq!(idle["state"], "idle");
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

async fn replay_finished_calls(
    count: u64,
    events: impl Fn(u64) -> [Value; 2],
    check: impl Fn(&Value),
) -> usize {
    let (mut h, mut c) = initialized().await;
    let mut request = begin(&mut h, &mut c, 2).await;
    let through = 2 * count + 1;
    for seq in (1..through).step_by(2) {
        c.ok(
            &request,
            json!({"events":events(seq),
            "through":through,"nextAfter":seq+1,"done":false}),
        );
        let call = update(&mut h, "tool_call_update").await;
        assert_eq!(call["status"], "completed");
        check(&call);
        drop(call);
        request = c.call("session.history").await;
        assert_eq!(request["params"]["after"], seq + 1);
    }
    let retained = allocation::live();
    c.ok(&request, page(through, json!([])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    h.state("idle").await;
    assert_eq!(h.frame().await["id"], 2);
    h.finish().await;
    retained
}

async fn measure_allocations(measure: impl Future<Output = ()>) {
    const CHILD: &str = "DIM_TEST_ACP_TOOL_ALLOCATIONS";
    const COMPLETED: &str = "DIM_TEST_ACP_TOOL_ALLOCATIONS_COMPLETED";
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    if std::env::var(CHILD).as_deref() != Ok(test) {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, test)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains(COMPLETED),
            "allocation child did not complete ({}): {stdout}{}",
            child.status,
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    measure.await;
    println!("{COMPLETED}");
}

#[tokio::test]
async fn finished_edit_patches_are_released_during_replay() {
    measure_allocations(async {
        let hunks = format!("@@ -1,2 +1,2 @@\n {}\n-old\n+new\n", "x".repeat(60 * 1024));
        let edit = |seq| {
            completed_call(
                seq,
                "edit",
                json!({"path":"out","edits":[{"oldText":"old","newText":"new"}]}),
                json!({"content":"edited","structuredContent":{"fileChange":{
                    "path":"/out","operation":"modify","hunks":hunks
                }}}),
            )
        };
        let check_patch = |call: &Value| {
            let diff = &call["content"][1];
            assert_eq!(diff["type"], "diff");
            assert!(diff["patch"]["text"].as_str().unwrap().ends_with(&hunks));
        };
        let few_edits = replay_finished_calls(8, edit, check_patch).await;
        let many_edits = replay_finished_calls(128, edit, check_patch).await;
        eprintln!("edit replay={few_edits}/{many_edits}");
        assert!(many_edits < few_edits + 512 * 1024);
    })
    .await;
}

#[tokio::test]
async fn finished_tool_payloads_are_released_during_replay_and_after_resume() {
    measure_allocations(async {
        let write = |seq| completed_write(seq, 128 * 1024);
        let check_input = |call: &Value| {
            assert_eq!(
                call["rawInput"]["content"].as_str().unwrap().len(),
                128 * 1024
            );
        };
        let short = replay_finished_calls(8, write, check_input).await;
        let long = replay_finished_calls(48, write, check_input).await;
        let (h, _c) = resume_with_finished_writes(8).await;
        let few = allocation::live();
        h.finish().await;
        let (h, _c) = resume_with_finished_writes(48).await;
        let many = allocation::live();
        h.finish().await;
        eprintln!(
            "replay={short}/{long} resume={few}/{many} peak={}",
            allocation::peak()
        );
        assert!(long < short + 512 * 1024);
        assert!(many < few + 512 * 1024);
    })
    .await;
}

type Calls = std::collections::BTreeMap<String, Value>;

async fn batch(h: &mut Harness, branch: &str, replayed: bool) -> Calls {
    let mut calls = Calls::new();
    for index in 0..if replayed { 4 } else { 10 } {
        let patch = update(h, "tool_call_update").await;
        let id = patch["toolCallId"].as_str().unwrap().to_owned();
        assert!(patch.get("rawOutput").is_none() && patch.get("_meta").is_none());
        assert!(!patch.to_string().contains("hidden"));
        let call = calls.entry(id).or_insert_with(|| json!({}));
        for (key, value) in patch.as_object().unwrap() {
            if !matches!(key.as_str(), "toolCallId" | "sessionUpdate") {
                assert_ne!(&call[key], value, "unchanged field in {patch}");
                call[key] = value.clone();
            }
        }
        if replayed {
            assert!(matches!(
                patch["status"].as_str(),
                Some("completed" | "failed")
            ));
            continue;
        }
        match index {
            0 => {
                assert_eq!(patch["name"], "read");
                assert_eq!(patch["status"], "pending");
                assert!(patch.get("rawInput").is_none());
            }
            1 => assert_eq!(patch["rawInput"]["offset"], 2),
            4 => assert_eq!(patch["status"], "in_progress"),
            5 => assert_eq!(patch["content"][0]["content"]["text"], "early"),
            _ => {}
        }
    }
    assert_eq!(calls.len(), 4);
    for (id, name, title, status, text) in [
        ("a", "read", "Read notes:2", "failed", "read failed"),
        ("b", "mcp_opaque", "docs/find/item", "completed", "match"),
        ("c", "write", "Write new", "completed", "written"),
        ("orphan", "", "", "completed", "unknown"),
    ] {
        let call = &calls[&json!([branch, "request", id]).to_string()];
        assert_eq!(call["name"].as_str().unwrap_or_default(), name);
        assert_eq!(call["title"].as_str().unwrap_or_default(), title);
        assert_eq!(call["status"], status);
        assert_eq!(call["content"][0]["content"]["text"], text);
        assert_eq!(
            call["content"].as_array().unwrap().len(),
            if id == "b" { 2 } else { 1 }
        );
        if id == "b" {
            assert_eq!(call["content"][1]["content"]["data"], "AQID");
        }
        if id == "a" {
            let path = std::fs::canonicalize("/tmp").unwrap().join("notes");
            assert_eq!(call["locations"], json!([{"path":path,"line":2}]));
            assert_eq!(call["kind"], "read");
        }
    }
    calls
}

#[tokio::test]
async fn live_tools_and_replay_fold_identically_across_branches() {
    let (mut h, mut c) = open(false).await;
    let events = tool_events();
    let mut live = Calls::new();
    for branch in ["main", "child"] {
        if branch == "child" {
            c.event("main", changed("child", 18));
            c.switched("child").await;
            reload_warning(&mut h).await;
        }
        for event in &events {
            c.event(branch, event.clone());
        }
        live.extend(batch(&mut h, branch, false).await);
    }
    assert_eq!(live.len(), 8);
    c.event("child", message("barrier", 18));
    c.event("child", terminal("barrier", 19, "applied"));
    update(&mut h, "user_message").await;
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({})).await;
    let tree = json!({"defaultBranchId":"child","branches":[
        {"branchId":"main","state":"ended","head":18},
        {"branchId":"child","state":"open","head":19,"parentBranchId":"main","branchPoint":17}
    ]});
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(19, json!([]))).await;
    let mut replayed = Calls::new();
    for (branch, through) in [("main", 17), ("child", 19)] {
        c.answer("session.history", page(through, json!(events)))
            .await;
        replayed.extend(batch(&mut h, branch, true).await);
    }
    c.answer("session.branches", tree).await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 3);
    assert_eq!(live, replayed);
    h.finish().await;
}

#[tokio::test]
async fn resume_without_replay_announces_only_open_calls_before_offline_settlement() {
    let (mut h, mut c) = initialized().await;
    h.request(
        2,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":12})).await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":12,
        "turn":{"sequence":1,"turnId":"turn","ended":false}}),
    )
    .await;
    let events = tool_events();
    c.answer(
        "session.history",
        page(
            12,
            json!([
                step(
                    2,
                    "tool-result",
                    json!({"results":[{"call_id":"old","result":{"content":"old"}}]})
                ),
                events[0],
                events[1],
                events[3]
            ]),
        ),
    )
    .await;
    c.directory("main").await;
    let call = update(&mut h, "tool_call_update").await;
    assert_eq!(call["status"], "in_progress");
    assert_eq!(call["name"], "read");
    assert_eq!(call["rawInput"]["path"], "notes");
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    assert_eq!(h.frame().await["id"], 2);
    c.frames.send(json!("fixture")).unwrap();
    c.answer("session.attach", json!({"sequence":14})).await;
    c.directory("main").await;
    let read = c.call("session.history").await;
    assert_eq!(read["params"]["after"], 12);
    c.ok(
        &read,
        page(
            14,
            json!([step(
                14,
                "tool-result",
                json!({"results":[
                    {"call_id":"a","result":{"content":"done"}}
                ]})
            )]),
        ),
    );
    update(&mut h, "session_info_update").await;
    let result = update(&mut h, "tool_call_update").await;
    assert_eq!(result["toolCallId"], call["toolCallId"]);
    assert_eq!(result["status"], "completed");
    assert_eq!(result["content"][0]["content"]["text"], "done");
    h.finish().await;
}

#[tokio::test]
async fn detaching_a_command_keeps_the_same_entry_until_the_background_result() {
    for fast_exit in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event(
            "main",
            step(
                9,
                "tool-call",
                json!({"calls":[
                    {"id":"c","name":"exec","input":{"command":"build","runInBackground":true}}
                ]}),
            ),
        );
        let call = update(&mut h, "tool_call_update").await;
        assert_eq!(call["name"], "exec");
        c.event(
            "main",
            step(
                10,
                "tool-start",
                json!({"call_id":"c","call_event_id":"step-9"}),
            ),
        );
        let running = update(&mut h, "tool_call_update").await;
        assert_eq!(running["status"], "in_progress");
        assert_eq!(running["toolCallId"], call["toolCallId"]);
        c.event("main", json!({"sequence":11,"create_at":1,"type":"exec","name":"started",
        "data":{"turn_id":"turn","request_id":"request","call_id":"c","task_id":"task","description":"build","output_path":""}}));
        let state = update(&mut h, "state_update").await;
        assert_eq!(state["background"][0]["toolCallId"], call["toolCallId"]);
        let detached = step(
            if fast_exit { 13 } else { 12 },
            "tool-result",
            json!({"results":[{"call_id":"c","result":{"content":"detached"}}]}),
        );
        if !fast_exit {
            c.event("main", detached.clone());
            let preview = update(&mut h, "tool_call_update").await;
            assert!(preview.get("status").is_none());
            assert_eq!(preview["toolCallId"], call["toolCallId"]);
        }
        c.event(
        "main",
        json!({"sequence":if fast_exit { 12 } else { 13 },"create_at":1,"type":"exec","name":"ended",
        "data":{"task_id":"task","status":"completed","result":{"content":"built"}}}),
    );
        let result = update(&mut h, "tool_call_update").await;
        assert_eq!(result["toolCallId"], call["toolCallId"]);
        assert_eq!(result["status"], "completed");
        assert_eq!(result["content"][0]["content"]["text"], "built");
        assert_eq!(
            update(&mut h, "state_update").await["background"],
            json!([])
        );
        if fast_exit {
            c.event("main", detached);
            h.request(3, "session/list", json!({})).await;
            c.answer("session.list", json!([])).await;
            assert_eq!(h.frame().await["id"], 3);
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn stored_tool_images_arrive_with_the_whole_result_live_and_on_replay() {
    let (mut h, mut c) = open(false).await;
    let event = step(
        9,
        "tool-result",
        json!({"results":[
            {"call_id":"photo","result":{"content":[
                {"type":"text","text":"before"},
                {"type":"image","source":{"type":"file","fileId":"photo","mediaType":"image/png"}},
                {"type":"image","source":{"type":"file","fileId":"missing","mediaType":"image/png"}},
                {"type":"text","text":"after"}
            ]}}
        ]}),
    );
    let mut frames = Vec::new();
    for live in [true, false] {
        if live {
            c.event("main", event.clone());
        } else {
            let page_request = begin(&mut h, &mut c, 4).await;
            c.ok(&page_request, page(9, json!([event])));
        }
        let read = c.call("attachment.read").await;
        assert_eq!(read["params"]["fileId"], "photo");
        if live {
            h.request(3, "session/list", json!({})).await;
            c.answer("session.list", json!([])).await;
            assert_eq!(h.frame().await["id"], 3);
        }
        c.ok(&read, json!({"data":"AQID","eof":false}));
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
        let missing = c.call("attachment.read").await;
        assert_eq!(missing["params"]["fileId"], "missing");
        c.reject(&missing, "storage_failed");
        let result = update(&mut h, "tool_call_update").await;
        assert_eq!(result["status"], "completed");
        let blocks = result["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 4);
        assert_eq!(blocks[0]["content"]["text"], "before");
        assert_eq!(blocks[1]["content"]["data"], "AQID");
        assert_eq!(
            blocks[2]["content"]["text"],
            "[Image omitted: the stored file could not be read.]"
        );
        assert_eq!(blocks[3]["content"]["text"], "after");
        frames.push(result);
    }
    assert_eq!(frames[0], frames[1]);
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

#[tokio::test]
async fn interrupted_turns_settle_unfinished_calls_live_and_in_replay() {
    for status in ["failed", "cancelled"] {
        let (mut h, mut c) = open(false).await;
        let mut end = turn("turn", 12, Some("cancelled"));
        if status == "failed" {
            end["data"] = json!({"turn_id":"turn","status":"failed","error":"model interrupted"});
        }
        let events = [
            turn("turn", 9, None),
            step(10, "tool-use-start", json!({"call_id":"a","name":"read"})),
            step(
                11,
                "tool-start",
                json!({"call_id":"b","call_event_id":"batch"}),
            ),
            end,
        ];
        for event in &events {
            c.event("main", event.clone());
        }
        h.state("running").await;
        let pending = update(&mut h, "tool_call_update").await;
        let running = update(&mut h, "tool_call_update").await;
        assert_eq!(pending["status"], "pending");
        assert_eq!(running["status"], "in_progress");
        for live in [true, false] {
            if !live {
                let first = begin(&mut h, &mut c, 3).await;
                c.ok(&first, page(12, json!(events)));
                c.directory("main").await;
            }
            for call in [&pending, &running] {
                let result = update(&mut h, "tool_call_update").await;
                assert_eq!(result["toolCallId"], call["toolCallId"]);
                assert_eq!(result["status"], status);
                if !live {
                    assert_eq!(result["name"], call["name"]);
                }
            }
            if !live {
                update(&mut h, "replay_complete").await;
            }
            assert_eq!(update(&mut h, "state_update").await["state"], "idle");
        }
        assert_eq!(h.frame().await["id"], 3);
        h.finish().await;
    }
}

async fn pending_photo(h: &mut Harness, c: &mut Controls) -> Value {
    c.event(
        "main",
        step(
            9,
            "tool-use-start",
            json!({"call_id":"photo","name":"read"}),
        ),
    );
    assert_eq!(update(h, "tool_call_update").await["status"], "pending");
    c.event(
        "main",
        step(
            10,
            "tool-result",
            json!({"results":[{"call_id":"photo","result":{"content":[
                {"type":"text","text":"photo ready"},
                {"type":"image","source":{"type":"file","fileId":"photo","mediaType":"image/png"}}
            ]}}]}),
        ),
    );
    c.call("attachment.read").await
}

#[tokio::test]
async fn reconnect_retries_the_pending_tool_image_once() {
    let (mut h, mut c) = open(false).await;
    let read = pending_photo(&mut h, &mut c).await;
    let gap = reconnect_read(&mut c, "fixture", 10).await;
    assert_eq!(gap["params"]["after"], 10);
    mark_history_end("session");
    c.ok(&gap, page(10, json!([])));
    update(&mut h, "session_info_update").await;
    h.history_complete().await;
    let retry = c.call("attachment.read").await;
    assert_eq!(retry["params"], read["params"]);
    c.ok(&retry, json!({"data":"AQID","eof":false}));
    c.answer("attachment.read", json!({"data":"","eof":true}))
        .await;
    let result = update(&mut h, "tool_call_update").await;
    assert_eq!(result["status"], "completed");
    assert_eq!(result["content"][1]["content"]["data"], "AQID");
    h.finish().await;
}

#[tokio::test]
async fn closing_keeps_the_tool_result_without_a_late_image() {
    let (mut h, mut c) = open(false).await;
    let read = pending_photo(&mut h, &mut c).await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    assert_eq!(c.next_method().await, "session.detach");
    let result = update(&mut h, "tool_call_update").await;
    assert_eq!(
        result["toolCallId"],
        json!(["main", "request", "photo"]).to_string()
    );
    assert_eq!(result["status"], "completed");
    assert_eq!(result["content"][0]["content"]["text"], "photo ready");
    assert_eq!(
        result["content"][1]["content"]["text"],
        "[Image omitted: the stored file could not be read.]"
    );
    assert_eq!(h.frame().await["id"], 3);
    c.reject(&read, "storage_failed");
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

fn command_call() -> Value {
    step(
        10,
        "tool-call",
        json!({"calls":[{"id":"a","name":"exec","input":{"command":"build"}}]}),
    )
}

async fn open_command(h: &mut Harness, c: &Controls) -> Value {
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    c.event("main", command_call());
    let call = update(h, "tool_call_update").await;
    assert_eq!(call["status"], "pending");
    call["toolCallId"].clone()
}

#[tokio::test]
async fn switching_away_follows_only_previously_visible_calls() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    c.switched("child").await;
    assert_eq!(update(&mut h, "state_update").await["stopReason"], "error");
    reload_warning(&mut h).await;
    c.event(
        "main",
        step(
            12,
            "tool-call",
            json!({"calls":[
                {"id":"other","name":"read","input":{}}
            ]}),
        ),
    );
    c.event(
        "main",
        step(
            13,
            "tool-start",
            json!({"call_id":"a","call_event_id":"step-10"}),
        ),
    );
    c.event(
        "main",
        step(
            14,
            "tool-result",
            json!({"results":[
                {"call_id":"other","result":{"content":"hidden"}},
                {"call_id":"a","result":{"content":"built"}}
            ]}),
        ),
    );
    c.event("main", turn("turn", 15, Some("done")));
    c.event("main", changed("main", 16));
    let read = c.call("session.turn.get").await;
    c.ok(
        &read,
        json!({"branchId":"main","through":16,"turn":{"sequence":15,"turnId":"turn","ended":true}}),
    );
    let scan = c.latest_turn_scan(&read, 16).await;
    c.ok(&scan, page(16, json!([changed("main", 16)])));
    c.directory("main").await;
    c.event("main", turn("next", 17, None));
    let running = update(&mut h, "tool_call_update").await;
    assert_eq!(running["toolCallId"], id);
    assert_eq!(running["status"], "in_progress");
    let result = update(&mut h, "tool_call_update").await;
    assert_eq!(result["toolCallId"], id);
    assert_eq!(result["status"], "completed");
    assert_eq!(result["content"][0]["content"]["text"], "built");
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    h.finish().await;
}

#[tokio::test]
async fn switching_branches_keeps_both_images_during_the_second_read() {
    let (mut h, mut c) = open(false).await;
    c.event(
        "main",
        step(
            9,
            "tool-result",
            json!({"results":[{"call_id":"two","result":{"content":[
                {"type":"image","source":{"type":"file","fileId":"one","mediaType":"image/png"}},
                {"type":"image","source":{"type":"file","fileId":"two","mediaType":"image/png"}}
            ]}}]}),
        ),
    );
    c.answer("attachment.read", json!({"eof":false,"data":"AQID"}))
        .await;
    c.answer("attachment.read", json!({"eof":true,"data":""}))
        .await;
    let pending = c.call("attachment.read").await;
    assert_eq!(pending["params"]["fileId"], "two");
    c.event("main", changed("child", 10));
    c.switched("child").await;
    reload_warning(&mut h).await;
    c.event("child", turn("next", 9, None));
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    c.ok(&pending, json!({"eof":false,"data":"BAUG"}));
    c.answer("attachment.read", json!({"eof":true,"data":""}))
        .await;
    let result = update(&mut h, "tool_call_update").await;
    assert_eq!(result["status"], "completed");
    assert_eq!(result["content"][0]["content"]["data"], "AQID");
    assert_eq!(result["content"][1]["content"]["data"], "BAUG");
    h.finish().await;
}

#[tokio::test]
async fn closing_a_shared_view_finishes_foreground_calls_before_idle() {
    for external in [false, true] {
        let (mut h, mut c) = open(false).await;
        let id = open_command(&mut h, &c).await;
        c.event("main",json!({"sequence":11,"create_at":1,"type":"exec","name":"started",
            "data":{"turn_id":"turn","request_id":"request","call_id":"b","task_id":"task","description":"test","output_path":""}}));
        let task = update(&mut h, "tool_call_update").await;
        assert_eq!(task["status"], "in_progress");
        update(&mut h, "state_update").await;
        if external {
            c.frames.send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}})).unwrap();
        } else {
            h.request(3, "session/close", json!({"sessionId":"session"}))
                .await;
            c.directory("main").await;
            c.clients(2).await;
            assert_eq!(c.next_method().await, "session.detach");
        }
        let result = update(&mut h, "tool_call_update").await;
        assert_eq!(result["toolCallId"], id);
        assert_eq!(result["status"], "cancelled");
        let idle = update(&mut h, "state_update").await;
        assert_eq!(idle["state"], "idle");
        assert_eq!(idle["stopReason"], "cancelled");
        assert_eq!(idle["background"][0]["toolCallId"], task["toolCallId"]);
        if !external {
            assert_eq!(h.frame().await["id"], 3);
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn an_incomplete_replay_does_not_reopen_a_finished_command() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event(
        "main",
        step(
            11,
            "tool-result",
            json!({"results":[{"call_id":"a","result":{"content":"built"}}]}),
        ),
    );
    c.event("main", turn("turn", 12, Some("done")));
    let live = update(&mut h, "tool_call_update").await;
    assert_eq!(live["toolCallId"], id);
    assert_eq!(live["status"], "completed");
    h.state("idle").await;
    let first = begin(&mut h, &mut c, 3).await;
    c.ok(&first,json!({"through":12,"nextAfter":10,"done":false,"events":[turn("turn",9,None),
        step(10,"tool-call",json!({"calls":[{"id":"a","name":"exec","input":{"command":"build"}}]}))]}));
    let second = c.call("session.history").await;
    c.reject(&second, "service_reloading");
    let response = h.frame().await;
    assert_eq!(response["id"], 3, "{response}");
    assert_eq!(response["error"]["code"], -32001);
    c.event("main", turn("next", 13, None));
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    h.finish().await;
}

#[tokio::test]
async fn replay_emits_an_open_call_once_at_the_cut() {
    let (mut h, mut c) = initialized().await;
    let first = begin(&mut h, &mut c, 2).await;
    let events = tool_events();
    c.ok(&first, page(13, json!(&events[..5])));
    c.directory("main").await;
    let call = update(&mut h, "tool_call_update").await;
    assert_eq!(call["status"], "in_progress");
    assert_eq!(call["name"], "read");
    assert_eq!(call["rawInput"]["offset"], 2);
    assert_eq!(call["content"][0]["content"]["text"], "early");
    for name in ["mcp_opaque", "write"] {
        let call = update(&mut h, "tool_call_update").await;
        assert_eq!(call["name"], name);
        assert_eq!(call["status"], "pending");
    }
    update(&mut h, "replay_complete").await;
    h.state("idle").await;
    assert_eq!(h.frame().await["id"], 2);
    h.finish().await;
}

#[tokio::test]
async fn resuming_an_older_background_command_reads_its_original_input_when_available() {
    for found in [true, false] {
        let (mut h, mut c) = initialized_with(Daemon::ToolRead).await;
        h.request(
            2,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp"}),
        )
        .await;
        c.answer("session.attach", json!({"sequence":8})).await;
        c.directory("main").await;
        let read = c.call("session.turn.get").await;
        c.ok(&read,json!({"branchId":"main","through":8,"turn":{"turnId":"turn","sequence":8,"ended":true}}));
        let scan = c.latest_turn_scan(&read, 8).await;
        c.ok(&scan, page(8, json!([])));
        c.answer("session.exec.pending", tasks("main", 8)).await;
        let read = c.call("session.tool.get").await;
        assert_eq!(
            read["params"],
            json!({"sessionId":"session","branchId":"main","requestId":"r","callId":"c","through":8})
        );
        let input = json!({"command":"build","title":"Build project","runInBackground":true});
        if found {
            c.ok(
                &read,
                json!({"branchId":"main","through":8,"call":{
                    "turn_id":"t","request_id":"r","call":{"id":"c","name":"exec","input":input}
                }}),
            );
        } else {
            c.reject(&read, "service_reloading");
        }
        c.directory("main").await;
        let current = update(&mut h, "tool_call_update").await;
        assert_eq!(current["toolCallId"], json!(["main", "r", "c"]).to_string());
        assert_eq!(current["status"], "in_progress");
        if found {
            assert_eq!(current["title"], "Build project");
            assert_eq!(current["name"], "exec");
            assert_eq!(current["rawInput"], input);
        } else {
            assert_eq!(current["title"], "blocked");
            assert!(current.get("rawInput").is_none());
        }
        let idle = update(&mut h, "state_update").await;
        assert_eq!(idle["background"][0]["toolCallId"], current["toolCallId"]);
        assert_eq!(h.frame().await["id"], 2);
        h.finish().await;
    }
}

#[tokio::test]
async fn tool_images_leave_output_room_for_the_next_live_message() {
    let (mut h, mut c) = open(false).await;
    let mut blocks = vec![json!({"type":"text","text":"before"})];
    for i in 0..4 {
        blocks.push(json!({"type":"image","source":{"type":"file","fileId":format!("photo-{i}"),"mediaType":"image/png"}}));
    }
    blocks.push(json!({"type":"text","text":"after"}));
    c.event(
        "main",
        step(
            9,
            "tool-result",
            json!({"results":[{"call_id":"big","result":{"content":blocks}}]}),
        ),
    );
    let data = "A".repeat(4 * 1024 * 1024 - 1024);
    for _ in 0..4 {
        c.answer("attachment.read", json!({"data":data,"eof":false}))
            .await;
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
    }
    let start = timeout_at(h.deadline, h.peer.fill_buf())
        .await
        .unwrap()
        .unwrap();
    assert!(!start.is_empty());
    let text = "y".repeat(8192);
    c.event("main", delta(10, "text", &text));
    let result = update(&mut h, "tool_call_update").await;
    assert_eq!(result["status"], "completed");
    let content = result["content"].as_array().unwrap();
    assert_eq!(content[0]["content"]["text"], "before");
    for part in &content[1..3] {
        assert_eq!(part["content"]["data"].as_str().unwrap().len(), data.len());
    }
    for part in &content[3..5] {
        assert!(
            part["content"]["text"]
                .as_str()
                .unwrap()
                .contains("frame limit")
        );
    }
    assert_eq!(content[5]["content"]["text"], "after");
    assert_eq!(
        update(&mut h, "agent_message_chunk").await["content"]["text"],
        text
    );
    h.finish().await;
}

async fn command_on_previous_branch() -> (Harness, Controls, Value) {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    c.switched("child").await;
    assert_eq!(update(&mut h, "state_update").await["stopReason"], "error");
    reload_warning(&mut h).await;
    (h, c, id)
}

fn delayed_result() -> Value {
    step(
        13,
        "tool-result",
        json!({"call_event_id":"step-10","results":[
            {"call_id":"a","result":{"content":"built"}}
        ]}),
    )
}

async fn return_snapshot(c: &mut Controls) -> Value {
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":15,
        "turn":{"turnId":"next","sequence":15,"ended":false}}),
    )
    .await;
    c.call("session.branches").await
}

fn main_at_next_turn() -> Value {
    json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":15,"state":"open"}]})
}

async fn expect_built(h: &mut Harness, id: &Value) {
    let end = update(h, "tool_call_update").await;
    assert_eq!(end["toolCallId"], *id);
    assert_eq!(end["status"], "completed");
    assert_eq!(end["content"][0]["content"]["text"], "built");
}

#[tokio::test]
async fn returning_to_a_branch_preserves_a_result_delivered_after_the_snapshot() {
    let (mut h, mut c, id) = command_on_previous_branch().await;
    c.event("main", changed("main", 12));
    let verify = return_snapshot(&mut c).await;
    c.ok(&verify, main_at_next_turn());
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    c.event("main", delayed_result());
    c.event("main", delayed_result());
    c.event("main", delta(16, "text", "ready"));
    expect_built(&mut h, &id).await;
    assert_eq!(
        update(&mut h, "agent_message_chunk").await["content"]["text"],
        "ready"
    );
    h.finish().await;
}

#[tokio::test]
async fn resuming_without_replay_preserves_a_result_held_during_the_branch_change() {
    let (mut h, mut c, id) = command_on_previous_branch().await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":15})).await;
    c.answer("session.branches", main_at_next_turn()).await;
    let verify = return_snapshot(&mut c).await;
    c.event("main", delayed_result());
    c.ok(&verify, main_at_next_turn());
    expect_built(&mut h, &id).await;
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

#[tokio::test]
async fn a_call_still_open_in_the_return_snapshot_has_one_owner() {
    let (mut h, mut c, id) = command_on_previous_branch().await;
    c.event("main", changed("main", 12));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":12,
        "turn":{"turnId":"turn","sequence":9,"ended":false}}),
    )
    .await;
    c.answer(
        "session.history",
        page(
            12,
            json!([
                step(
                    10,
                    "tool-call",
                    json!({"calls":[{"id":"a","name":"exec","input":{"command":"build"}}]})
                ),
                changed("child", 11),
                changed("main", 12)
            ]),
        ),
    )
    .await;
    c.directory("main").await;
    let current = update(&mut h, "tool_call_update").await;
    assert_eq!(current["toolCallId"], id);
    assert_eq!(current["status"], "pending");
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    c.event("main", delayed_result());
    expect_built(&mut h, &id).await;
    c.event("main", turn("turn", 14, Some("done")));
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    assert_eq!(c.next_method().await, "session.detach");
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

#[tokio::test]
async fn child_replay_keeps_the_parent_command_live_until_exit() {
    for status in ["completed", "failed"] {
        let (mut h, mut c) = open(false).await;
        let history = [
            turn("turn", 9, None),
            step(
                10,
                "tool-call",
                json!({"calls":[{"id":"a","name":"exec","input":{"command":"build","runInBackground":true}}]}),
            ),
            json!({"sequence":11,"create_at":1,"type":"exec","name":"started","data":{
            "turn_id":"turn","request_id":"request","call_id":"a",
            "task_id":"task","description":"build","output_path":""}}),
            step(
                12,
                "tool-result",
                json!({"call_event_id":"step-10","results":[
                    {"call_id":"a","result":{"content":"detached"}}
                ]}),
            ),
            turn("turn", 13, Some("done")),
        ];
        for event in &history {
            c.event("main", event.clone());
        }
        h.state("running").await;
        let id = update(&mut h, "tool_call_update").await["toolCallId"].clone();
        assert_eq!(h.state("running").await["background"][0]["toolCallId"], id);
        assert_eq!(h.state("idle").await["background"][0]["toolCallId"], id);
        c.event("main", changed("child", 15));
        c.switched("child").await;
        reload_warning(&mut h).await;
        c.event("child", turn("next", 9, None));
        let running = update(&mut h, "state_update").await;
        assert_eq!(running["state"], "running");
        assert_eq!(running["background"][0]["toolCallId"], id);
        h.request(3, "session/resume", replay()).await;
        c.answer("session.attach", json!({})).await;
        c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","state":"open","head":15},
            {"branchId":"child","state":"open","head":9,"parentBranchId":"main","branchPoint":13}
        ]}),
    )
    .await;
        c.answer("session.history", page(9, json!([]))).await;
        let ancestor = c.call("session.history").await;
        assert_eq!(ancestor["params"]["through"], 13);
        c.ok(&ancestor, page(13, json!(history)));
        let child = c.call("session.history").await;
        let parent = update(&mut h, "tool_call_update").await;
        assert_eq!(parent["toolCallId"], id);
        assert_eq!(parent["status"], "in_progress");
        assert_eq!(parent["content"][0]["content"]["text"], "detached");
        c.reject(&child, "service_reloading");
        let failed = h.frame().await;
        assert_eq!(failed["id"], 3);
        assert!(failed["error"].is_object());
        c.event(
            "main",
            json!({"sequence":16,"create_at":1,"type":"exec","name":"ended",
        "data":{"task_id":"task","status":status,"result":{"content":"built"}}}),
        );
        let end = update(&mut h, "tool_call_update").await;
        assert_eq!(end["toolCallId"], id);
        assert_eq!(end["status"], status);
        assert_eq!(end["content"][0]["content"]["text"], "built");
        let cleared = update(&mut h, "state_update").await;
        assert_eq!(cleared["state"], "running");
        assert_eq!(cleared["background"], json!([]));
        h.finish().await;
    }
}
fn close_externally(c: &Controls) {
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}))
        .unwrap();
}

#[tokio::test]
async fn switch_refresh_back_to_the_same_branch_preserves_the_result() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    let stale = c.call("session.turn.get").await;
    c.event("child", permission(9, "full-access"));
    c.event("main", changed("main", 12));
    let fresh = c.call("session.turn.get").await;
    assert_eq!(fresh["params"]["branchId"], "main");
    c.event("main", delayed_result());
    c.event("main", turn("turn", 14, Some("done")));
    c.ok(
        &fresh,
        json!({"branchId":"main","through":14,
            "turn":{"turnId":"turn","sequence":14,"ended":true}}),
    );
    let scan = c.latest_turn_scan(&fresh, 14).await;
    c.ok(&scan, page(14, json!([])));
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main",
        "branches":[{"branchId":"main","head":14,"state":"open"}]}),
    )
    .await;
    c.reject(&stale, "service_reloading");
    expect_built(&mut h, &id).await;
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    h.finish().await;
}

#[tokio::test]
async fn overflow_during_switch_does_not_cancel_an_already_finished_tool() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    let read = c.call("session.turn.get").await;
    c.event("main", delayed_result());
    c.event("main", turn("turn", 14, Some("done")));
    for seq in 1..=2 {
        c.event("child", delta(seq, "text", &"x".repeat(4 * 1024 * 1024)));
    }
    c.ok(&read, json!({"branchId":"child","through":0,"turn":null}));
    c.directory("child").await;
    c.switched("child").await;
    c.event("child", turn("next", 9, None));
    expect_built(&mut h, &id).await;
    assert_eq!(update(&mut h, "state_update").await["stopReason"], "error");
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    reload_warning(&mut h).await;
    close_externally(&c);
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "cancelled"
    );
    h.finish().await;
}

#[tokio::test]
async fn switching_reports_only_visible_results_before_the_snapshot_and_close() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    let _switch = c.call("session.turn.get").await;
    c.event("main", delta(12, "text", "held"));
    let mut result = delayed_result();
    result["data"]["results"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"call_id":"other","result":{"content":"hidden"}}));
    c.event("main", result);
    expect_built(&mut h, &id).await;
    close_externally(&c);
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "cancelled"
    );
    h.finish().await;
}

#[tokio::test]
async fn switching_waits_for_the_command_result_after_detachment() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    let read = c.call("session.turn.get").await;
    c.event("main",json!({"sequence":12,"create_at":1,"type":"exec","name":"started",
        "data":{"turn_id":"turn","request_id":"request","call_id":"a","task_id":"task","description":"build","output_path":""}}));
    c.event(
        "main",
        step(
            13,
            "tool-result",
            json!({"results":[{"call_id":"a","result":{"content":"detached"}}]}),
        ),
    );
    c.event(
        "main",
        json!({"sequence":14,"create_at":1,"type":"exec","name":"ended",
        "data":{"task_id":"task","status":"completed","result":{"content":"built"}}}),
    );
    expect_built(&mut h, &id).await;
    c.ok(&read, json!({"branchId":"child","through":0,"turn":null}));
    c.directory("child").await;
    assert_eq!(update(&mut h, "state_update").await["stopReason"], "error");
    reload_warning(&mut h).await;
    c.event("child", turn("next", 9, None));
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    h.finish().await;
}

#[tokio::test]
async fn external_close_releases_received_results_before_cancelling_open_calls() {
    for end in [false, true] {
        let (mut h, mut c) = open(false).await;
        let id = open_command(&mut h, &c).await;
        c.event(
            "main",
            step(
                11,
                "tool-call",
                json!({"calls":[{"id":"b","name":"read","input":{}}]}),
            ),
        );
        let other = update(&mut h, "tool_call_update").await["toolCallId"].clone();
        let _first = begin(&mut h, &mut c, 3).await;
        c.event("main", delayed_result());
        if end {
            c.event("main", turn("turn", 14, Some("done")));
        }
        close_externally(&c);
        let error = h.frame().await;
        assert_eq!(error["id"], 3);
        assert_eq!(error["error"]["code"], -32002);
        expect_built(&mut h, &id).await;
        let cancelled = update(&mut h, "tool_call_update").await;
        assert_eq!(cancelled["toolCallId"], other);
        assert_eq!(cancelled["status"], "cancelled");
        let idle = update(&mut h, "state_update").await;
        assert_eq!(idle["state"], "idle");
        assert_eq!(
            idle["stopReason"],
            if end { "end_turn" } else { "cancelled" }
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn a_replayed_result_is_final_even_if_the_session_closes_before_verification() {
    for arrival in ["before", "after", "history only"] {
        let (mut h, mut c) = open(false).await;
        let id = open_command(&mut h, &c).await;
        let first = begin(&mut h, &mut c, 3).await;
        if arrival == "before" {
            c.event("main", delayed_result());
        }
        c.ok(
            &first,
            page(
                13,
                json!([turn("turn", 9, None), command_call(), delayed_result()]),
            ),
        );
        let _verify = c.call("session.branches").await;
        expect_built(&mut h, &id).await;
        if arrival == "after" {
            c.event("main", delayed_result());
        }
        close_externally(&c);
        let error = h.frame().await;
        assert_eq!(error["id"], 3);
        assert_eq!(error["error"]["code"], -32002);
        assert_eq!(update(&mut h, "state_update").await["state"], "idle");
        h.finish().await;
    }
}

#[tokio::test]
async fn a_closed_replay_rpc_and_notice_settle_the_visible_call_once() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    let first = begin(&mut h, &mut c, 3).await;
    c.reject(&first, "session_closed");
    let reply = h.frame().await;
    assert_eq!(reply["id"], 3);
    assert_eq!(reply["error"]["code"], -32002);
    let closed = update(&mut h, "tool_call_update").await;
    assert_eq!(closed["toolCallId"], id);
    assert_eq!(closed["status"], "cancelled");
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    close_externally(&c);
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

#[tokio::test]
async fn interrupted_replay_releases_received_submission_warnings_once() {
    for disconnected in [true, false] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "key").await;
        c.unseen().await;
        let submit = c.call("session.submit").await;
        let event = input(&submit, "message", 9);
        c.event("main", event.clone());
        c.event("main", terminal("message", 10, "applied"));
        update(&mut h, "user_message").await;
        assert_eq!(h.frame().await["result"]["messageId"], "message");

        let _read = begin(&mut h, &mut c, 4).await;
        c.ok(&submit, warned(inserted(&submit, event)));
        h.request(5, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 5);
        if disconnected {
            let gap = reconnect_read(&mut c, "fixture", 10).await;
            mark_history_end("session");
            c.ok(&gap, page(10, json!([])));
        } else {
            close_externally(&c);
        }
        let error = h.frame().await;
        assert_eq!(error["id"], 4);
        assert_eq!(
            error["error"]["code"],
            if disconnected { -32001 } else { -32002 }
        );
        warnings(&mut h).await;
        if disconnected {
            update(&mut h, "session_info_update").await;
            h.history_complete().await;
        }
        h.request(6, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 6);
        h.finish().await;
    }
}

#[path = "display/schedules.rs"]
mod schedules;

#[tokio::test]
async fn detachment_on_the_previous_branch_during_replay() {
    let (mut h, mut c, id) = command_on_previous_branch().await;
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","state":"open","head":11},
            {"branchId":"child","state":"open","head":8,"parentBranchId":"main","branchPoint":8}
        ]}),
    )
    .await;
    let read = c.call("session.history").await;
    c.event(
        "main",
        json!({"sequence":12,"create_at":1,"type":"exec","name":"started",
        "data":{"turn_id":"turn","request_id":"request","call_id":"a",
        "task_id":"job","description":"build","output_path":""}}),
    );
    c.event(
        "main",
        step(
            13,
            "tool-result",
            json!({"call_event_id":"step-10","results":[
                {"call_id":"a","result":{"content":"detached"}}
            ]}),
        ),
    );
    c.event(
        "main",
        json!({"sequence":14,"create_at":1,"type":"exec","name":"ended",
        "data":{"task_id":"job","status":"failed","result":{"content":"build failed"}}}),
    );
    c.reject(&read, "service_reloading");
    assert_eq!(h.frame().await["error"]["code"], -32001);
    loop {
        let frame = h.frame().await;
        let call = &frame["params"]["update"];
        if call["sessionUpdate"] == "state_update" {
            assert_eq!(call["background"][0]["toolCallId"], id);
            continue;
        }
        assert_eq!(call["toolCallId"], id);
        if matches!(
            call["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) {
            assert_eq!(call["status"], "failed", "{call}");
            assert_eq!(call["content"][0]["content"]["text"], "build failed");
            break;
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn close_during_the_return_switch() {
    let (mut h, mut c, id) = command_on_previous_branch().await;
    c.event("main", changed("main", 12));
    let _read = c.call("session.turn.get").await;
    c.event("main", delayed_result());
    close_externally(&c);
    expect_built(&mut h, &id).await;
    h.request(3, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

#[tokio::test]
async fn replay_finishes_before_the_first_live_tool_notice() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    let read = begin(&mut h, &mut c, 3).await;
    c.ok(
        &read,
        page(
            13,
            json!([turn("turn", 9, None), command_call(), delayed_result()]),
        ),
    );
    let verify = c.call("session.branches").await;
    let id = Value::String(json!(["main", "request", "a"]).to_string());
    expect_built(&mut h, &id).await;
    c.event("main", command_call());
    c.reject(&verify, "session_closed");
    assert_eq!(h.frame().await["error"]["code"], -32002);
    loop {
        let frame = h.frame().await;
        let update = &frame["params"]["update"];
        if update["state"] == "idle" {
            break;
        }
        assert!(update["toolCallId"] != id, "{update}");
    }
    h.finish().await;
}

#[tokio::test]
async fn closing_while_replay_reads_an_already_tracked_result_keeps_its_failure() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    let read = begin(&mut h, &mut c, 3).await;
    let result = step(
        13,
        "tool-result",
        json!({"results":[{"call_id":"a","result":{
            "isError":true,"content":[{"type":"text","text":"plot failed"},
            {"type":"image","source":{"type":"file","fileId":"plot","mediaType":"image/png"}}]
        }}]}),
    );
    c.ok(
        &read,
        page(13, json!([turn("turn", 9, None), command_call(), result])),
    );
    let image = c.call("attachment.read").await;
    close_externally(&c);
    let error = h.frame().await;
    assert_eq!(error["id"], 3);
    assert_eq!(error["error"]["code"], -32002);
    let failure = update(&mut h, "tool_call_update").await;
    assert_eq!(failure["toolCallId"], id);
    assert_eq!(failure["status"], "failed");
    assert_eq!(failure["content"][0]["content"]["text"], "plot failed");
    assert_eq!(
        failure["content"][1]["content"]["text"],
        "[Image omitted: the stored file could not be read.]"
    );
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    c.ok(&image, json!({"data":"AQID","eof":true}));
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

async fn file_result(name: &str, change: Value) -> Value {
    let (mut h, c) = open(false).await;
    c.event(
        "main",
        step(
            9,
            "tool-call",
            json!({"calls":[
                {"id":"a","name":name,"input":{"path":"other"}}
            ]}),
        ),
    );
    update(&mut h, "tool_call_update").await;
    let mut result =
        json!({"content":"preview","structuredContent":{"fileChange":change,"diff":"display"}});
    c.event(
        "main",
        step(
            10,
            "tool-completed",
            json!({
                "call_event_id":"step-9","call_id":"a","result":result
            }),
        ),
    );
    let early = update(&mut h, "tool_call_update").await;
    assert_eq!(early["content"].as_array().unwrap().len(), 1);
    result["content"] = json!("done");
    c.event(
        "main",
        step(
            11,
            "tool-result",
            json!({"results":[{"call_id":"a","result":result}]}),
        ),
    );
    let done = update(&mut h, "tool_call_update").await;
    assert_eq!(done["content"][0]["content"]["text"], "done");
    h.finish().await;
    done["content"][1].clone()
}

#[tokio::test]
async fn reconnect_then_close_keeps_the_final_patch_while_an_image_is_loading() {
    let (mut h, mut c) = open(false).await;
    c.event(
        "main",
        step(9, "tool-use-start", json!({"call_id":"a","name":"edit"})),
    );
    let pending = update(&mut h, "tool_call_update").await;
    let hunks = "@@ -1 +1 @@\n-old\n+new\n";
    let result = json!({
        "content":[{"type":"text","text":"edited"},
            {"type":"image","source":{"type":"file","fileId":"plot","mediaType":"image/png"}}],
        "structuredContent":{"fileChange":{"path":"/note","operation":"modify","hunks":hunks}}
    });
    c.event(
        "main",
        step(
            10,
            "tool-result",
            json!({"results":[{"call_id":"a","result":result}]}),
        ),
    );
    let read = c.call("attachment.read").await;
    let gap = reconnect_read(&mut c, "fixture", 10).await;
    mark_history_end("session");
    c.ok(&gap, page(10, json!([])));
    update(&mut h, "session_info_update").await;
    h.history_complete().await;
    let retry = c.call("attachment.read").await;
    assert_eq!(retry["params"], read["params"]);
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    assert_eq!(c.next_method().await, "session.detach");
    let done = update(&mut h, "tool_call_update").await;
    assert_eq!(done["toolCallId"], pending["toolCallId"]);
    assert_eq!(done["status"], "completed");
    assert_eq!(done["content"][0]["content"]["text"], "edited");
    assert_eq!(
        done["content"][1]["content"]["text"],
        "[Image omitted: the stored file could not be read.]"
    );
    assert_eq!(
        done["content"][2]["patch"]["text"],
        format!("diff --git /note /note\n--- /note\n+++ /note\n{hunks}")
    );
    assert_eq!(h.frame().await["id"], 3);
    c.ok(&retry, json!({"data":"AQID","eof":true}));
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

#[tokio::test]
async fn file_patches_apply_without_changing_the_hunks_or_resolving_the_input_path() {
    use std::{fs, process::Command};
    for (before, hunks, after) in [
        (None, "@@ -0,0 +1 @@\n+first\n", "first\n"),
        (Some("old\n"), "@@ -1 +1 @@\n-old\n+new\n", "new\n"),
        (Some("old\r\n"), "@@ -1 +1 @@\n-old\r\n+new\r\n", "new\r\n"),
        (
            Some("old"),
            "@@ -1 +1 @@\n-old\n\\ No newline at end of file\n+new\n\\ No newline at end of file\n",
            "new",
        ),
        (
            Some("a\n1\n2\n3\n4\n5\n6\n7\nb\n"),
            "@@ -1,4 +1,4 @@\n-a\n+A\n 1\n 2\n 3\n@@ -6,4 +6,4 @@\n 5\n 6\n 7\n-b\n+B\n",
            "A\n1\n2\n3\n4\n5\n6\n7\nB\n",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("note");
        let (name, operation) = if let Some(old) = before {
            fs::write(&file, old).unwrap();
            ("edit", "modify")
        } else {
            ("write", "add")
        };
        let diff = file_result(
            name,
            json!({"path":file,"operation":operation,"hunks":hunks}),
        )
        .await;
        assert_eq!(diff["type"], "diff");
        assert_eq!(
            diff["changes"],
            json!([{"path":file,"operation":operation}])
        );
        assert_eq!(diff["patch"]["format"], "git_patch");
        let patch = diff["patch"]["text"].as_str().unwrap();
        assert_eq!(&patch[patch.find("@@ ").unwrap()..], hunks);
        let path = file.to_str().unwrap();
        assert!(patch.starts_with(&format!("diff --git {path} {path}\n")));
        fs::write(root.join("change.patch"), patch).unwrap();
        let output = Command::new("git")
            .current_dir(&root)
            .args(["-c", "core.autocrlf=false", "apply", "--whitespace=nowarn"])
            .arg(format!("-p{}", root.components().count()))
            .arg("change.patch")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read(&file).unwrap(), after.as_bytes());
    }
}

#[tokio::test]
async fn file_patch_headers_match_git_quoting() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "two words",
        "tab\tquote\"\\\n",
        "中文",
        " \x01\x07\x08\x0b\x0c\r\x1b\x7f",
    ] {
        let path = dir.path().canonicalize().unwrap().join(name);
        std::fs::write(&path, "added\n").unwrap();
        let git = std::process::Command::new("git")
            .current_dir(dir.path())
            .args([
                "-c",
                "core.quotePath=true",
                "diff",
                "--no-index",
                "--src-prefix=/",
                "--dst-prefix=/",
                "/dev/null",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(git.status.code(), Some(1));
        let expected = String::from_utf8(git.stdout).unwrap();
        let diff = file_result(
            "write",
            json!({
                "path":path,"operation":"add","hunks":"@@ -0,0 +1 @@\n+added\n"
            }),
        )
        .await;
        let patch = diff["patch"]["text"].as_str().unwrap();
        for marker in ["diff --git ", "--- ", "+++ "] {
            let header = expected
                .lines()
                .find(|line| line.starts_with(marker))
                .unwrap();
            assert!(
                patch.lines().any(|line| line == header),
                "{patch:?} lacks {header:?}"
            );
        }
    }
}

#[tokio::test]
async fn file_changes_use_execution_side_paths_and_omit_absent_patches() {
    let long = format!(r"\\?\C:\{}\file", "x\\".repeat(130));
    for (raw, path) in [
        (r"\\?\C:\one", r"C:\one"),
        (r"\\?\UNC\host\share\file", r"\\host\share\file"),
        (r"\\?\unc\host\share\file", r"\\host\share\file"),
        (r"\\?\C:\dir\aux.txt", r"\\?\C:\dir\aux.txt"),
        (r"\\?\C:\Lpt1", r"\\?\C:\Lpt1"),
        (r"\\?\C:\dir.\one", r"\\?\C:\dir.\one"),
        (r"\\?\C:\file ", r"\\?\C:\file "),
        (long.as_str(), long.as_str()),
    ] {
        let mut change = json!({"path":raw,"operation":"modify"});
        let plain = file_result("edit", change.clone()).await;
        assert_eq!(
            plain["changes"],
            json!([{"path":path,"operation":"modify"}])
        );
        assert!(plain.get("patch").is_none());
        let hunks = "@@ -1 +1 @@\n-x\n+y\n";
        change["hunks"] = json!(hunks);
        let diff = file_result("edit", change).await;
        assert_eq!(diff["changes"], plain["changes"]);
        let quoted = serde_json::to_string(path).unwrap();
        let tab = if path.contains(' ') { "\t" } else { "" };
        assert_eq!(
            diff["patch"]["text"],
            format!("diff --git {quoted} {quoted}\n--- {quoted}{tab}\n+++ {quoted}{tab}\n{hunks}")
        );
    }
    for change in [
        json!({"path":"relative","operation":"add"}),
        json!({"path":"C:relative","operation":"modify"}),
        json!({"path":r"\\host","operation":"modify"}),
        json!({"path":"/null\0byte","operation":"modify"}),
        json!({"path":"/file","operation":"delete"}),
        json!({"path":"/file","operation":"modify","hunks":null}),
        json!({"path":"/file","operation":"modify","hunks":"display only"}),
    ] {
        assert!(file_result("write", change).await.is_null());
    }
}

#[tokio::test]
async fn file_changes_require_a_successful_write_or_edit_call() {
    let (mut h, c) = open(false).await;
    c.event(
        "main",
        step(
            9,
            "tool-call",
            json!({"calls":[
                {"id":"m","name":"mcp_docs_write_hd7dbf1154b0f","input":{},
                 "mcp":{"serverId":"docs","toolName":"write"}},
                {"id":"e","name":"edit","input":{}},
                {"id":"r","name":"read","input":{}},
                {"id":"l","name":"write","input":{"path":"new","content":"created"}}
            ]}),
        ),
    );
    for _ in 0..4 {
        update(&mut h, "tool_call_update").await;
    }
    let fields = json!({"fileChange":{"path":"/file","operation":"add"}});
    c.event("main", step(10,"tool-result", json!({"results":[
        {"call_id":"m","result":{"content":"mcp","structuredContent":fields}},
        {"call_id":"e","result":{"content":"failure","isError":true,"structuredContent":fields}},
        {"call_id":"r","result":{"content":"read","structuredContent":fields}},
        {"call_id":"l","result":{"content":"legacy","structuredContent":{"diff":"--- /dev/null\n"}}},
        {"call_id":"unknown","result":{"content":"unknown","structuredContent":fields}}
    ]})));
    for _ in 0..5 {
        let done = update(&mut h, "tool_call_update").await;
        assert_eq!(done["content"].as_array().unwrap().len(), 1);
        assert!(done["content"][0]["content"]["text"].is_string());
    }
    h.finish().await;
}

#[tokio::test]
async fn file_changes_follow_open_calls_across_resume_and_branch_switches() {
    let (mut h, mut c) = initialized().await;
    h.request(
        2,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":10})).await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":10,
        "turn":{"sequence":9,"turnId":"turn","ended":false}}),
    )
    .await;
    let calls = step(
        10,
        "tool-call",
        json!({"calls":[{"id":"a","name":"write","input":{}}]}),
    );
    c.answer("session.history", page(10, json!([calls]))).await;
    c.directory("main").await;
    let pending = update(&mut h, "tool_call_update").await;
    h.state("running").await;
    assert_eq!(h.frame().await["id"], 2);
    c.event("main", changed("child", 11));
    c.switched("child").await;
    assert_eq!(update(&mut h, "state_update").await["stopReason"], "error");
    reload_warning(&mut h).await;
    let mut result = delayed_result();
    result["sequence"] = json!(12);
    result["data"]["results"][0]["result"]["structuredContent"] = json!({
        "fileChange":{"path":"/remote/a","operation":"add","hunks":"@@ -0,0 +1 @@\n+a\n"}
    });
    c.event("main", result);
    let done = update(&mut h, "tool_call_update").await;
    assert_eq!(done["toolCallId"], pending["toolCallId"]);
    assert_eq!(done["content"][1]["changes"][0]["path"], "/remote/a");
    assert_eq!(done["content"][1]["patch"]["format"], "git_patch");
    h.finish().await;
}

#[tokio::test]
async fn file_patch_bytes_count_against_the_tool_image_budget() {
    let (mut h, mut c) = open(false).await;
    c.event(
        "main",
        step(
            9,
            "tool-call",
            json!({"calls":[{"id":"a","name":"write","input":{}}]}),
        ),
    );
    update(&mut h, "tool_call_update").await;
    let hunks = format!("@@ -0,0 +1 @@\n+{}\n", "a".repeat(4096));
    let data = "A".repeat(4 * 1024 * 1024 - 1024);
    c.event("main",step(10,"tool-result",json!({"results":[{"call_id":"a","result":{
        "content":[
            {"type":"image","source":{"type":"base64","mediaType":"image/png","data":data}},
            {"type":"image","source":{"type":"file","fileId":"photo","mediaType":"image/png"}}
        ],
        "structuredContent":{"fileChange":{"path":"/a","operation":"add","hunks":hunks}}
    }}]})));
    c.answer("attachment.read", json!({"data":data,"eof":false}))
        .await;
    c.answer("attachment.read", json!({"data":"","eof":true}))
        .await;
    let done = update(&mut h, "tool_call_update").await;
    assert_eq!(
        done["content"][0]["content"]["data"]
            .as_str()
            .unwrap()
            .len(),
        data.len()
    );
    assert!(
        done["content"][1]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("frame limit")
    );
    assert!(
        done["content"][2]["patch"]["text"]
            .as_str()
            .unwrap()
            .ends_with(&hunks)
    );
    h.finish().await;
}
