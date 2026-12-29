use super::resume::changed;
use super::*;

fn model_entry(provider: &str, id: &str, efforts: &[&str]) -> Value {
    json!({
        "providerId": provider,
        "model": {
            "id": id,
            "name": format!("{provider} {id}"),
            "capabilities": {"reasoning": !efforts.is_empty()},
            "metadata": {
                "reasoning": {
                    "supported": !efforts.is_empty(),
                    "effortOptions": efforts,
                }
            }
        }
    })
}

fn rate_limit_providers() -> Value {
    json!([{"providerId":"p1","displayName":"Provider 1","supportsUsage":true}])
}

fn rate_limit_usage(used: u64) -> Value {
    json!({
        "windows": [{
            "tokenUsed": used,
            "tokenCap": 100,
            "durationHours": 5,
            "expiresAt": "2027-01-01T00:00:00Z"
        }]
    })
}

fn goal_input(seq: u64, text: &str) -> Value {
    json!({
        "id": format!("g-{seq}"),
        "sequence": seq,
        "create_at": 1,
        "type": "input",
        "name": "message",
        "data": {
            "blocks": [{"type": "raw", "key": "goal:state", "text": text}]
        }
    })
}

fn title_notice(revision: u64, title: Option<&str>, source: Option<&str>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session.notice",
        "params": {
            "sessionId": "session",
            "source": "SessionStore",
            "kind": "title",
            "data": {
                "title": title,
                "titleRevision": revision,
                "titleSource": source,
            }
        }
    })
}

fn suggestion_notice(turn_id: &str, kind: &str, text: Option<&str>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session.notice",
        "params": {
            "sessionId": "session",
            "source": "PromptSuggestion",
            "kind": kind,
            "data": {
                "turnId": turn_id,
                "text": text,
            }
        }
    })
}

fn configured_event(seq: u64, provider: &str, model: &str) -> Value {
    json!({
        "id": format!("cfg-{seq}"),
        "sequence": seq,
        "create_at": 1,
        "type": "context",
        "name": "configured",
        "data": {
            "provider_id": provider,
            "model_id": model
        }
    })
}

fn consumed_event(seq: u64, input_id: &str) -> Value {
    json!({
        "id": format!("cons-{seq}"),
        "sequence": seq,
        "create_at": 1,
        "type": "input",
        "name": "consumed",
        "data": {
            "input_id": input_id
        }
    })
}

fn ask_user_event(seq: u64, call_id: &str) -> Value {
    json!({
        "id": format!("ask-{seq}"),
        "sequence": seq,
        "create_at": 1,
        "type": "step",
        "name": "tool-call",
        "data": {
            "turn_id": "t",
            "request_id": "req",
            "calls": [{
                "id": call_id,
                "name": "ask_user",
                "input": {
                    "questions": [{
                        "header": "Choice",
                        "question": "Pick one",
                        "options": [{"label": "A"}, {"label": "B"}],
                        "allowCustom": true
                    }]
                }
            }]
        }
    })
}

struct ExtServer {
    title_enabled: bool,
    models: Value,
    selected_provider: String,
    selected_model: String,
    providers: Value,
    goal: Option<Result<Value, &'static str>>,
    usage: Option<Result<Value, &'static str>>,
    rate_usage: u64,
}

impl Default for ExtServer {
    fn default() -> Self {
        Self {
            title_enabled: true,
            models: json!([
                model_entry("p1", "shared", &["low", "high"]),
                model_entry("p2", "shared", &["medium"]),
            ]),
            selected_provider: "p1".into(),
            selected_model: "shared".into(),
            providers: rate_limit_providers(),
            goal: Some(Ok(json!({"branchId": "main", "through": 0, "goal": null}))),
            usage: Some(Ok(
                json!({"estimatedInputTokens": 120.0, "contextWindow": 1000.0}),
            )),
            rate_usage: 25,
        }
    }
}

impl ExtServer {
    fn answer_call(&self, c: &Controls, call: &Value) -> bool {
        match call["method"].as_str().unwrap_or_default() {
            "settings.read" => {
                c.ok(call, json!({"document": {"enabled": self.title_enabled}}));
                true
            }
            "account.providers" => {
                c.ok(call, self.providers.clone());
                true
            }
            "account.status" => {
                c.ok(call, json!({"account": {"id": "acct"}}));
                true
            }
            "account.usage" => {
                c.ok(call, rate_limit_usage(self.rate_usage));
                true
            }
            "provider.models.query" => {
                c.ok(call, json!({"models": self.models}));
                true
            }
            "session.model.preview" => {
                c.ok(
                    call,
                    json!({
                        "model": {
                            "providerId": self.selected_provider,
                            "modelId": self.selected_model,
                        }
                    }),
                );
                true
            }
            "session.goal.get" => match &self.goal {
                Some(Ok(value)) => {
                    let mut reply = value.clone();
                    if let Some(branch) = call["params"]["branchId"].as_str() {
                        reply["branchId"] = json!(branch);
                    }
                    if let Some(at) = call["params"]["through"].as_u64()
                        && reply["through"].as_u64().unwrap_or(0) == 0
                        && reply["goal"].is_null()
                    {
                        reply["through"] = json!(at);
                    }
                    c.ok(call, reply);
                    true
                }
                Some(Err(code)) => {
                    c.reject(call, code);
                    true
                }
                None => false,
            },
            "session.context.usage" => match &self.usage {
                Some(Ok(value)) => {
                    c.ok(call, value.clone());
                    true
                }
                Some(Err(code)) => {
                    c.reject(call, code);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }
}

async fn init_ext(
    meta: Option<Value>,
    elicitation: bool,
    server: &ExtServer,
) -> (Harness, Controls, Value) {
    let (mut h, mut c) = start_with(Daemon::V2Extensions, true, 64 * 1024, String::new()).await;
    let mut caps = json!({});
    if elicitation {
        caps["elicitation"] = json!({"form": {}});
    }
    if let Some(meta) = meta {
        caps["_meta"] = meta;
    }
    h.request(
        1,
        "initialize",
        json!({
            "protocolVersion": 2,
            "info": {"name": "client", "version": "1"},
            "capabilities": caps,
        }),
    )
    .await;
    let init = loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                assert!(server.answer_call(&c, &call), "unexpected call during init: {call}");
            }
            frame = h.frame() => {
                assert_eq!(frame["id"], 1, "{frame}");
                break frame;
            }
        }
    };
    (h, c, init)
}

async fn drive_until_reply(
    h: &mut Harness,
    c: &mut Controls,
    id: u64,
    server: &ExtServer,
    mut on_call: impl FnMut(&Controls, Value) -> bool,
) -> (Value, Vec<Value>) {
    let mut frames = Vec::new();
    loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                if !on_call(c, call.clone()) {
                    assert!(server.answer_call(c, &call), "unexpected call: {call}");
                }
            }
            frame = h.frame() => {
                if frame.get("id") == Some(&json!(id)) {
                    return (frame, frames);
                }
                frames.push(frame);
            }
        }
    }
}

async fn drive_until_frame(
    h: &mut Harness,
    c: &mut Controls,
    server: &ExtServer,
    mut predicate: impl FnMut(&Value) -> bool,
) -> (Value, Vec<Value>) {
    let mut seen = Vec::new();
    loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                assert!(server.answer_call(c, &call), "unexpected call: {call}");
            }
            frame = h.frame() => {
                if predicate(&frame) {
                    return (frame, seen);
                }
                seen.push(frame);
            }
        }
    }
}

async fn open_new_ext(
    h: &mut Harness,
    c: &mut Controls,
    req_id: u64,
    server: &ExtServer,
) -> (Value, Vec<Value>) {
    h.request(req_id, "session/new", json!({"cwd": "/tmp"}))
        .await;
    drive_until_reply(h, c, req_id, server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.create" => {
                c.ok(&call, json!({"sessionId": "session"}));
                true
            }
            "session.attach" => {
                c.ok(
                    &call,
                    json!({
                        "sequence": 0,
                        "model": {
                            "providerId": server.selected_provider,
                            "modelId": server.selected_model,
                        }
                    }),
                );
                true
            }
            "session.branches" => {
                c.ok(
                    &call,
                    json!({"defaultBranchId": "main", "branches": [{"branchId": "main", "head": 0, "state": "open"}]}),
                );
                true
            }
            "session.history" => {
                c.ok(&call, page(0, json!([])));
                true
            }
            "session.turn.get" => {
                c.ok(&call, json!({"branchId": "main", "through": 0, "turn": null}));
                true
            }
            _ => false,
        }
    })
    .await
}

#[tokio::test]
async fn v2_handshake_declaration_matrix_and_undeclared_isolation() {
    let server = ExtServer::default();

    let (mut h, c, init) = init_ext(None, false, &server).await;
    assert!(
        init["result"]["capabilities"].get("_meta").is_none(),
        "{init}"
    );
    h.request(2, "_lody/rate_limits/get", json!({})).await;
    let err = h.frame().await;
    assert_eq!(err["id"], 2);
    assert_eq!(err["error"]["code"], -32601, "{err}");
    drop(c);
    h.finish().await;

    let (h, c, init) = init_ext(
        Some(json!({
            "ai.lody/session_title": {"version": 1},
            "ai.lody/usage": {"version": 1},
            "ai.lody/prompt_suggestions": {"version": 1},
        })),
        false,
        &server,
    )
    .await;
    let meta = &init["result"]["capabilities"]["_meta"];
    assert_eq!(
        meta,
        &json!({
            "ai.lody/session_title": {"version": 1},
            "ai.lody/usage": {"version": 1},
            "ai.lody/prompt_suggestions": {"version": 1},
        })
    );
    assert!(meta.get("ai.lody/rate_limits").is_none());
    assert!(meta.get("ai.lody/goal").is_none());
    assert!(meta.get("lody").is_none());
    drop(c);
    h.finish().await;

    let (h, c, init) = init_ext(
        Some(json!({
            "ai.lody/session_title": {"version": 1},
            "ai.lody/model_capabilities": {"version": 1},
            "ai.lody/rate_limits": {"version": 1},
            "ai.lody/goal": {"version": 1},
            "ai.lody/usage": {"version": 1},
            "ai.lody/prompt_suggestions": {"version": 1},
        })),
        false,
        &server,
    )
    .await;
    let meta = &init["result"]["capabilities"]["_meta"];
    assert_eq!(
        meta,
        &json!({
            "ai.lody/session_title": {"version": 1},
            "ai.lody/usage": {"version": 1},
            "ai.lody/rate_limits": {"version": 1, "query": true},
            "ai.lody/prompt_suggestions": {"version": 1},
        })
    );
    assert!(meta.get("ai.lody/goal").is_none());
    assert!(meta.get("lody").is_none());
    drop(c);
    h.finish().await;

    let (h, c, init) = init_ext(
        Some(json!({"lody": {"promptSuggestions": {"version": 1}}})),
        false,
        &server,
    )
    .await;
    let meta = &init["result"]["capabilities"]["_meta"];
    assert_eq!(
        meta,
        &json!({
            "ai.lody/session_title": {"version": 1},
            "ai.lody/usage": {"version": 1},
            "ai.lody/rate_limits": {"version": 1, "query": true},
            "ai.lody/prompt_suggestions": {"version": 1},
        })
    );
    assert!(meta.get("ai.lody/goal").is_none());
    assert!(meta.get("lody").is_none());
    drop(c);
    h.finish().await;

    let (h, c, init) = init_ext(
        Some(json!({
            "ai.lody/usage": null,
            "ai.lody/prompt_suggestions": {"version": 2},
            "lody": {
                "usage": {"version": 1},
                "promptSuggestions": {"version": 1},
            }
        })),
        false,
        &server,
    )
    .await;
    let meta = &init["result"]["capabilities"]["_meta"];
    assert_eq!(
        meta,
        &json!({
            "ai.lody/session_title": {"version": 1},
            "ai.lody/rate_limits": {"version": 1, "query": true},
        })
    );
    assert!(meta.get("ai.lody/usage").is_none());
    assert!(meta.get("ai.lody/prompt_suggestions").is_none());
    drop(c);
    h.finish().await;

    let (h, c, init) = init_ext(
        Some(json!({"lody": {"sessionTitle": {"version": 2}, "rateLimits": {"version": 2}}})),
        false,
        &server,
    )
    .await;
    assert_eq!(
        init["result"]["capabilities"]["_meta"],
        json!({"ai.lody/usage": {"version": 1}})
    );
    drop(c);
    h.finish().await;

    let (mut h, c, init) = init_ext(
        Some(json!({
            "ai.lody/future_feature": {"version": 1},
            "ai.lody/subagent_events": {"version": 1},
            "ai.lody/session_history": {"version": 2},
            "ai.lody/usage": null,
            "ai.lody/prompt_suggestions": {"version": 2},
        })),
        false,
        &server,
    )
    .await;
    assert!(
        init["result"]["capabilities"].get("_meta").is_none(),
        "{init}"
    );
    h.request(2, "_lody/rate_limits/get", json!({})).await;
    let err = h.frame().await;
    assert_eq!(err["id"], 2);
    assert_eq!(err["error"]["code"], -32601, "{err}");
    drop(c);
    h.finish().await;
}

#[tokio::test]
async fn v2_model_capabilities_keep_duplicate_ids_under_v2_values_only_in_responses() {
    let server = ExtServer::default();
    let expected = json!({
        "ai.lody/model_capabilities": {
            "version": 1,
            "models": {
                "p1/shared": {"effortValues": ["provider-default", "low", "high"]},
                "p2/shared": {"effortValues": ["provider-default", "medium"]},
            }
        }
    });

    let (mut h, mut c, _) = init_ext(
        Some(json!({"ai.lody/model_capabilities": {"version": 1}})),
        false,
        &server,
    )
    .await;

    h.request(2, "session/options", json!({"cwd": "/tmp"}))
        .await;
    let (opts, _) = drive_until_reply(&mut h, &mut c, 2, &server, |_, _| false).await;
    assert_eq!(opts["result"]["_meta"], expected, "{opts}");

    let (opened, _) = open_new_ext(&mut h, &mut c, 3, &server).await;
    assert_eq!(opened["result"]["_meta"], expected, "{opened}");
    let (usage_frame, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    assert_eq!(usage_frame["params"]["update"]["used"], 120);

    h.request(
        4,
        "session/set_config_option",
        json!({"sessionId": "session", "configId": "model", "type": "id", "value": "p2/shared"}),
    )
    .await;
    let (configured, updates) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        if call["method"] == "session.model.update" {
            c.ok(
                &call,
                json!({
                    "outcome": "adopted",
                    "model": {"providerId": "p2", "modelId": "shared"}
                }),
            );
            return true;
        }
        false
    })
    .await;
    assert!(configured["result"].is_object(), "{configured}");
    assert!(configured["result"].get("_meta").is_none(), "{configured}");
    for frame in &updates {
        if frame["params"]["update"]["sessionUpdate"] == "config_option_update" {
            assert!(frame["params"]["update"].get("_meta").is_none(), "{frame}");
        }
    }

    h.request(
        5,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    let (resumed, _) = drive_until_reply(&mut h, &mut c, 5, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => {
                c.ok(&call, json!({"sequence": 1}));
                true
            }
            "session.branches" => {
                c.ok(
                    &call,
                    json!({"defaultBranchId": "main", "branches": [{"branchId": "main", "head": 1, "state": "open"}]}),
                );
                true
            }
            _ => false,
        }
    })
    .await;
    assert_eq!(resumed["result"]["_meta"], expected, "{resumed}");
    h.finish().await;

    let (mut h, mut c, _) = init_ext(None, false, &server).await;
    h.request(2, "session/options", json!({"cwd": "/tmp"}))
        .await;
    let (opts, _) = drive_until_reply(&mut h, &mut c, 2, &server, |_, _| false).await;
    assert!(opts["result"].get("_meta").is_none(), "{opts}");
    let (opened, _) = open_new_ext(&mut h, &mut c, 3, &server).await;
    assert!(opened["result"].get("_meta").is_none(), "{opened}");
    h.finish().await;
}

#[tokio::test]
async fn v2_title_source_and_goal_clear_with_null_across_branch_switch_and_reload() {
    let mut server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(
        Some(json!({
            "ai.lody/session_title": {"version": 1},
            "ai.lody/goal": {"version": 1},
        })),
        false,
        &server,
    )
    .await;
    let (opened, _) = open_new_ext(&mut h, &mut c, 2, &server).await;
    assert!(opened["result"]["sessionId"].is_string());
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;

    c.frames
        .send(title_notice(1, Some("Auto"), Some("auto")))
        .unwrap();
    let (f, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
    })
    .await;
    assert_eq!(f["params"]["update"]["title"], "Auto");
    assert_eq!(
        f["params"]["update"]["_meta"]["ai.lody/title_source"],
        "generated"
    );

    c.frames
        .send(title_notice(2, Some("Manual"), Some("manual")))
        .unwrap();
    let (f, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
    })
    .await;
    assert_eq!(f["params"]["update"]["title"], "Manual");
    assert_eq!(
        f["params"]["update"]["_meta"]["ai.lody/title_source"],
        "explicit"
    );

    c.frames.send(title_notice(3, Some("Plain"), None)).unwrap();
    let (f, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
    })
    .await;
    assert_eq!(f["params"]["update"]["title"], "Plain");
    assert_eq!(
        f["params"]["update"]["_meta"].get("ai.lody/title_source"),
        Some(&Value::Null),
        "{f}"
    );

    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 10,
        "goal": {"objective": "Ship v2", "status": {"kind": "active"}, "evaluator": false}
    })));
    c.event(
        "main",
        goal_input(
            10,
            "<dim-goal kind=\"state\" status=\"active\">Ship v2</dim-goal>",
        ),
    );
    let (f, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
    })
    .await;
    assert!(f["params"]["update"].get("title").is_none(), "{f}");
    assert_eq!(
        f["params"]["update"]["_meta"]["ai.lody/goal"],
        json!({"objective": "Ship v2", "status": "active"})
    );

    server.goal = Some(Ok(json!({"branchId": "child", "through": 2, "goal": null})));
    c.event("main", changed("child", 11));
    let f = loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.turn.get" => c.ok(&call, json!({"branchId": "child", "through": 2, "turn": null})),
                    "session.history" => c.ok(&call, page(2, json!([]))),
                    "session.branches" => c.ok(&call, json!({"defaultBranchId": "child", "branches": [{"branchId": "child", "head": 2, "state": "open"}]})),
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                if frame["params"]["update"]["sessionUpdate"] == "session_info_update" {
                    break frame;
                }
            }
        }
    };
    assert!(f["params"]["update"].get("title").is_none(), "{f}");
    assert_eq!(
        f["params"]["update"]["_meta"].get("ai.lody/goal"),
        Some(&Value::Null),
        "{f}"
    );

    server.goal = Some(Ok(json!({
        "branchId": "child",
        "through": 3,
        "goal": {"objective": "Keep going", "status": {"kind": "active"}, "evaluator": false}
    })));
    c.event(
        "child",
        goal_input(
            3,
            "<dim-goal kind=\"state\" status=\"active\">Keep going</dim-goal>",
        ),
    );
    let (f, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
    })
    .await;
    assert_eq!(
        f["params"]["update"]["_meta"]["ai.lody/goal"]["status"],
        "active"
    );

    server.goal = Some(Ok(json!({
        "branchId": "child",
        "through": 3,
        "goal": {"objective": "Keep going", "status": {"kind": "paused", "reason": "interrupted_reload"}, "evaluator": false}
    })));
    c.frames.send(json!("restarted-instance")).unwrap();
    let mut got_paused = false;
    while !got_paused {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.attach" => c.ok(&call, json!({"sequence": 3, "title": "Plain", "titleRevision": 3})),
                    "session.branches" => c.ok(&call, json!({"defaultBranchId": "child", "branches": [{"branchId": "child", "head": 3, "state": "open"}]})),
                    "session.history" => c.ok(&call, page(3, json!([]))),
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                if frame["params"]["update"]["sessionUpdate"] == "session_info_update"
                    && frame["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
                {
                    assert_eq!(
                        frame["params"]["update"]["_meta"]["ai.lody/goal"],
                        json!({"objective": "Keep going", "status": "paused", "lastReason": "interrupted_reload"})
                    );
                    got_paused = true;
                }
            }
        }
    }
    h.finish().await;

    let (mut h, mut c, _) = init_ext(None, false, &server).await;
    let (opened, _) = open_new_ext(&mut h, &mut c, 2, &server).await;
    assert!(opened["result"]["sessionId"].is_string());
    c.frames
        .send(title_notice(1, Some("Plain"), Some("manual")))
        .unwrap();
    let (f, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
    })
    .await;
    assert_eq!(f["params"]["update"]["title"], "Plain");
    assert!(f["params"]["update"].get("_meta").is_none(), "{f}");
    h.finish().await;
}

#[tokio::test]
async fn v2_replay_holds_title_goal_and_usage_until_replay_complete() {
    let mut server = ExtServer {
        goal: Some(Ok(json!({
            "branchId": "main",
            "through": 5,
            "goal": {"objective": "Current goal", "status": {"kind": "active"}, "evaluator": false}
        }))),
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(
        Some(json!({
            "ai.lody/session_title": {"version": 1},
            "ai.lody/goal": {"version": 1},
        })),
        false,
        &server,
    )
    .await;

    h.request(
        2,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp", "replayFrom": {"type": "start"}}),
    )
    .await;

    let mut sent_live_titles = false;
    let (reply, frames) = drive_until_reply(&mut h, &mut c, 2, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => {
                c.ok(
                    &call,
                    json!({
                        "sequence": 5,
                        "title": "Old",
                        "titleRevision": 1,
                        "titleSource": "auto",
                        "model": {"providerId": "p1", "modelId": "shared"}
                    }),
                );
                true
            }
            "session.branches" => {
                c.ok(
                    &call,
                    json!({"defaultBranchId": "main", "branches": [{"branchId": "main", "head": 5, "state": "open"}]}),
                );
                true
            }
            "session.history" => {
                if !sent_live_titles {
                    sent_live_titles = true;
                    c.frames.send(title_notice(2, Some("Mid"), Some("auto"))).unwrap();
                    c.frames.send(title_notice(3, Some("Final"), Some("manual"))).unwrap();
                }
                c.ok(
                    &call,
                    page(
                        5,
                        json!([
                            goal_input(2, "<dim-goal kind=\"state\" status=\"active\">Old goal</dim-goal>"),
                            configured_event(3, "p1", "shared"),
                            turn("t1", 4, Some("done")),
                            goal_input(5, "<dim-goal kind=\"state\" status=\"active\">Current goal</dim-goal>")
                        ]),
                    ),
                );
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(reply["result"].is_object(), "{reply}");

    let marker = frames
        .iter()
        .position(|f| f["params"]["update"]["sessionUpdate"] == "replay_complete")
        .expect("replay_complete sent");
    for f in &frames[..marker] {
        let kind = f["params"]["update"]["sessionUpdate"].as_str();
        assert_ne!(kind, Some("session_info_update"), "early info update: {f}");
        assert_ne!(kind, Some("usage_update"), "early usage update: {f}");
    }
    let after = &frames[marker + 1..];
    let titles: Vec<_> = after
        .iter()
        .filter(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"].get("title").is_some()
        })
        .collect();
    assert_eq!(titles.len(), 1, "expected single current title: {after:?}");
    assert_eq!(titles[0]["params"]["update"]["title"], "Final");
    assert_eq!(
        titles[0]["params"]["update"]["_meta"]["ai.lody/title_source"],
        "explicit"
    );

    let goals: Vec<_> = after
        .iter()
        .filter(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        })
        .collect();
    assert_eq!(
        goals.len(),
        1,
        "expected goal before resume reply: {after:?}"
    );
    assert!(goals[0]["params"]["update"].get("title").is_none());
    assert_eq!(
        goals[0]["params"]["update"]["_meta"]["ai.lody/goal"],
        json!({"objective": "Current goal", "status": "active"})
    );

    let (usage_frame, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    assert_eq!(usage_frame["params"]["update"]["used"], 120);
    assert_eq!(usage_frame["params"]["update"]["size"], 1000);

    server.goal = Some(Err("service_reloading"));
    h.request(
        3,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    let (reply, frames) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => {
                c.ok(&call, json!({"sequence": 5, "title": "Final", "titleRevision": 3, "titleSource": "manual"}));
                true
            }
            "session.branches" => {
                c.ok(
                    &call,
                    json!({"defaultBranchId": "main", "branches": [{"branchId": "main", "head": 5, "state": "open"}]}),
                );
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(reply["result"].is_object(), "{reply}");
    assert!(
        !frames.iter().any(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        }),
        "failed goal read must not emit fake null: {frames:?}"
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_undeclared_usage_updates_handle_concurrent_model_change_and_not_configured_clear() {
    let server = ExtServer {
        usage: None,
        ..Default::default()
    };
    let (mut h, mut c, init) = init_ext(None, false, &server).await;
    assert!(init["result"]["capabilities"].get("_meta").is_none());

    let (opened, _) = open_new_ext(&mut h, &mut c, 2, &server).await;
    assert!(opened["result"]["sessionId"].is_string());

    let first_usage = c.call("session.context.usage").await;
    assert_eq!(first_usage["params"]["branchId"], "main");
    c.ok(
        &first_usage,
        json!({"estimatedInputTokens": 100.0, "contextWindow": 2000.0}),
    );
    let f = h.frame().await;
    assert_eq!(f["params"]["update"]["sessionUpdate"], "usage_update");
    assert_eq!(f["params"]["update"]["used"], 100);
    assert_eq!(f["params"]["update"]["size"], 2000);
    assert!(f["params"]["update"].get("_meta").is_none(), "{f}");

    c.event("main", turn("t1", 1, Some("done")));
    let in_flight = c.call("session.context.usage").await;

    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId": "session", "configId": "model", "type": "id", "value": "p2/shared"}),
    )
    .await;
    let (configured, _) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        if call["method"] == "session.model.update" {
            c.ok(
                &call,
                json!({"outcome": "adopted", "model": {"providerId": "p2", "modelId": "shared"}}),
            );
            return true;
        }
        false
    })
    .await;
    assert!(configured["result"].is_object(), "{configured}");

    c.ok(
        &in_flight,
        json!({"estimatedInputTokens": 150.0, "contextWindow": 2000.0}),
    );
    let second_usage = c.call("session.context.usage").await;
    c.ok(
        &second_usage,
        json!({"estimatedInputTokens": 250.0, "contextWindow": 4000.0}),
    );
    let mut updates = Vec::new();
    while updates.len() < 2 {
        let frame = h.frame().await;
        if frame["params"]["update"]["sessionUpdate"] == "usage_update" {
            updates.push(frame["params"]["update"].clone());
        }
    }
    assert_eq!(updates[1]["used"], 250);
    assert_eq!(updates[1]["size"], 4000);

    c.event("main", turn("t2", 3, Some("done")));
    let err_call = c.call("session.context.usage").await;
    c.reject(&err_call, "service_reloading");

    h.request(
        4,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    let (resumed, _) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => {
                c.ok(&call, json!({"sequence": 3}));
                true
            }
            "session.branches" => {
                c.ok(
                    &call,
                    json!({"defaultBranchId": "main", "branches": [{"branchId": "main", "head": 3, "state": "open"}]}),
                );
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(resumed["result"].is_object());
    let cleared_call = c.call("session.context.usage").await;
    c.reject(&cleared_call, "context_not_configured");
    loop {
        let frame = h.frame().await;
        if frame["params"]["update"]["sessionUpdate"] == "usage_update" {
            assert_eq!(
                frame["params"]["update"].get("used"),
                Some(&Value::Null),
                "{frame}"
            );
            assert_eq!(
                frame["params"]["update"].get("size"),
                Some(&Value::Null),
                "{frame}"
            );
            break;
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn v2_cold_resume_usage_scope_seeds_at_cutoff() {
    let server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(
        Some(json!({"ai.lody/usage": {"version": 1}})),
        false,
        &server,
    )
    .await;

    h.request(
        2,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp", "replayFrom": {"type": "start"}}),
    )
    .await;
    let (reply, _) = drive_until_reply(&mut h, &mut c, 2, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => {
                c.ok(&call, json!({"sequence": 5}));
                true
            }
            "session.branches" => {
                c.ok(
                    &call,
                    json!({"defaultBranchId": "main", "branches": [{"branchId": "main", "head": 5, "state": "open"}]}),
                );
                true
            }
            "session.history" => {
                c.ok(&call, page(5, json!([])));
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(reply["result"].is_object(), "{reply}");

    for (seq, total_in) in [(4, 99), (6, 6)] {
        let usage = json!({
            "id": format!("u{seq}"),
            "sequence": seq,
            "create_at": 1,
            "type": "model",
            "name": "usage",
            "data": {
                "turn_id": "t",
                "request_id": seq.to_string(),
                "usage": {
                    "promptTokens": total_in + 1,
                    "completionTokens": 2,
                    "totalTokens": total_in + 3,
                    "cacheReadTokens": 1
                }
            }
        });
        let end = json!({
            "id": format!("e{seq}"),
            "sequence": seq + 1,
            "create_at": 1,
            "type": "step",
            "name": "model-output-end",
            "data": {
                "turn_id": "t",
                "request_id": seq.to_string(),
                "status": "completed",
                "finish_reason": "end_turn"
            }
        });
        c.frames
            .send(json!({
                "jsonrpc": "2.0",
                "method": "session.event",
                "params": {
                    "sessionId": "session",
                    "branchId": "main",
                    "event": usage,
                    "usageSource": {"providerId": "p1", "modelId": "shared", "checked": true}
                }
            }))
            .unwrap();
        c.event("main", end);
    }

    let (frame, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["method"] == "_lody/session/usage_update"
    })
    .await;
    assert_eq!(frame["params"]["usage"]["inputTokens"], 6, "{frame}");
    assert_eq!(
        frame["params"]["modelUsage"]["p1/shared"]["inputTokens"], 6,
        "{frame}"
    );
    assert!(
        frame["params"]["_meta"]["ai.lody/usage_scope_id"]
            .as_str()
            .is_some(),
        "{frame}"
    );
    assert!(frame["params"]["_meta"].get("lody").is_none(), "{frame}");
    h.finish().await;
}

#[tokio::test]
async fn v2_rate_limits_query_and_refresh_on_turn_end_and_provider_change() {
    let mut server = ExtServer {
        providers: json!([
            {"providerId":"p1","displayName":"Provider 1","supportsUsage":true},
            {"providerId":"p2","displayName":"Provider 2","supportsUsage":true}
        ]),
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(
        Some(json!({"ai.lody/rate_limits": {"version": 1}})),
        false,
        &server,
    )
    .await;
    let (opened, _) = open_new_ext(&mut h, &mut c, 2, &server).await;
    assert!(opened["result"]["sessionId"].is_string());
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;

    h.request(3, "_lody/rate_limits/get", json!({})).await;
    let (limits, _) = drive_until_reply(&mut h, &mut c, 3, &server, |_, _| false).await;
    assert_eq!(
        limits["result"]["rateLimits"][0]["limitId"], "p1",
        "{limits}"
    );
    assert_eq!(
        limits["result"]["rateLimits"][0]["windows"][0]["usedPercent"],
        25.0
    );

    server.rate_usage = 50;
    c.event("main", turn("t1", 1, Some("done")));
    let (update, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["method"] == "_lody/rate_limits/update"
    })
    .await;
    assert_eq!(
        update["params"]["rateLimits"][0]["windows"][0]["usedPercent"],
        50.0
    );

    server.rate_usage = 75;
    server.providers = json!([
        {"providerId":"p1","displayName":"Provider 1","supportsUsage":true},
        {"providerId":"p2","displayName":"Provider 2","supportsUsage":true}
    ]);
    c.event("main", configured_event(2, "p2", "shared"));
    let (update, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["method"] == "_lody/rate_limits/update"
    })
    .await;
    assert_eq!(
        update["params"]["rateLimits"][0]["windows"][0]["usedPercent"],
        75.0
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_elicitation_uses_top_level_meta_only_when_declared() {
    let server = ExtServer::default();
    for (declared, meta) in [
        (true, Some(json!({"ai.lody/elicitation": {"version": 1}}))),
        (false, None),
    ] {
        let (mut h, mut c, _) = init_ext(meta, true, &server).await;
        let (opened, _) = open_new_ext(&mut h, &mut c, 2, &server).await;
        assert!(opened["result"]["sessionId"].is_string());
        drive_until_frame(&mut h, &mut c, &server, |f| {
            f["params"]["update"]["sessionUpdate"] == "usage_update"
        })
        .await;

        c.event("main", ask_user_event(1, "qcall"));
        let (req, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
            f["method"] == "elicitation/create"
        })
        .await;
        let custom = &req["params"]["requestedSchema"]["properties"]["custom0"];
        if declared {
            assert_eq!(
                req["params"]["_meta"]["ai.lody/elicitation"],
                json!({"version": 1}),
                "{req}"
            );
            assert!(req["params"]["_meta"].get("lody").is_none(), "{req}");
            assert_eq!(
                custom["_meta"]["ai.lody/elicitation"],
                json!({"version": 1, "customAnswerFor": "q0"}),
                "{custom}"
            );
            assert!(custom["_meta"].get("lody").is_none(), "{custom}");
        } else {
            assert!(req["params"].get("_meta").is_none(), "{req}");
            assert!(custom.get("_meta").is_none(), "{custom}");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn v2_prompt_suggestions_require_owned_turn_and_clear_on_transitions() {
    let server = ExtServer {
        goal: Some(Ok(
            json!({"branchId": "main", "through": 100, "goal": null}),
        )),
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(
        Some(json!({"ai.lody/prompt_suggestions": {"version": 1}})),
        false,
        &server,
    )
    .await;
    let (opened, _) = open_new_ext(&mut h, &mut c, 2, &server).await;
    assert!(opened["result"]["sessionId"].is_string());
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;

    c.event("main", turn("other", 1, None));
    c.event("main", consumed_event(2, "foreign-input"));
    c.event("main", turn("other", 3, Some("done")));
    h.request(3, "session/list", json!({})).await;
    let (list, _) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        assert_ne!(
            call["method"], "session.suggestion.request",
            "foreign turn must not request suggestion"
        );
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");

    h.request(
        4,
        "session/prompt",
        json!({"sessionId": "session", "prompt": [{"type": "text", "text": "hello"}]}),
    )
    .await;
    let (prompt_reply, _) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        if call["method"] == "session.submit" {
            let ev = input(&call, "mine-1", 4);
            c.ok(&call, inserted(&call, ev.clone()));
            c.event("main", ev);
            c.event("main", terminal("mine-1", 5, "applied"));
            return true;
        }
        false
    })
    .await;
    assert_eq!(prompt_reply["result"]["messageId"], "mine-1");

    c.event("main", turn("own-1", 6, None));
    c.event("main", consumed_event(7, "mine-1"));
    c.event("main", turn("own-1", 8, Some("done")));

    let mut requested = false;
    let (offered, _) = loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                if call["method"] == "session.suggestion.request" {
                    assert_eq!(call["params"]["turnId"], "own-1");
                    requested = true;
                    c.ok(&call, json!({"accepted": true}));
                    c.frames.send(suggestion_notice("own-1", "offer", Some("Next step?"))).unwrap();
                } else {
                    assert!(server.answer_call(&c, &call), "unexpected call: {call}");
                }
            }
            frame = h.frame() => {
                if frame["method"] == "_lody/session/prompt_suggestion" {
                    break (frame, Vec::<Value>::new());
                }
            }
        }
    };
    assert!(requested);
    assert_eq!(offered["params"]["sourceTurnId"], "own-1");
    assert_eq!(offered["params"]["result"]["text"], "Next step?");

    h.request(
        5,
        "session/prompt",
        json!({"sessionId": "session", "prompt": [{"type": "text", "text": "follow up"}]}),
    )
    .await;
    let (cleared, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["method"] == "_lody/session/prompt_suggestion"
    })
    .await;
    assert_eq!(cleared["params"]["sourceTurnId"], "own-1");
    assert_eq!(
        cleared["params"]["result"].get("text"),
        Some(&Value::Null),
        "{cleared}"
    );

    let (prompt2, _) = drive_until_reply(&mut h, &mut c, 5, &server, |c, call| {
        if call["method"] == "session.submit" {
            let ev = input(&call, "mine-2", 9);
            c.ok(&call, inserted(&call, ev.clone()));
            c.event("main", ev);
            c.event("main", terminal("mine-2", 10, "applied"));
            return true;
        }
        false
    })
    .await;
    assert_eq!(prompt2["result"]["messageId"], "mine-2");

    c.event("main", turn("own-2", 11, None));
    c.event("main", consumed_event(12, "mine-2"));
    c.event("main", turn("own-2", 13, Some("done")));
    loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                if call["method"] == "session.suggestion.request" {
                    assert_eq!(call["params"]["turnId"], "own-2");
                    c.ok(&call, json!({"accepted": true}));
                    c.frames.send(suggestion_notice("own-2", "offer", Some("Branch check?"))).unwrap();
                } else {
                    assert!(server.answer_call(&c, &call), "unexpected call: {call}");
                }
            }
            frame = h.frame() => {
                if frame["method"] == "_lody/session/prompt_suggestion" {
                    assert_eq!(frame["params"]["result"]["text"], "Branch check?");
                    break;
                }
            }
        }
    }

    c.event("main", changed("child", 14));
    let (cleared, _) = loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.turn.get" => c.ok(&call, json!({"branchId": "child", "through": 1, "turn": null})),
                    "session.history" => c.ok(&call, page(1, json!([]))),
                    "session.branches" => c.ok(&call, json!({"defaultBranchId": "child", "branches": [{"branchId": "child", "head": 1, "state": "open"}]})),
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                if frame["method"] == "_lody/session/prompt_suggestion" {
                    break (frame, Vec::<Value>::new());
                }
            }
        }
    };
    assert_eq!(cleared["params"]["sourceTurnId"], "own-2");
    assert_eq!(
        cleared["params"]["result"].get("text"),
        Some(&Value::Null),
        "{cleared}"
    );

    h.request(
        6,
        "session/prompt",
        json!({"sessionId": "session", "prompt": [{"type": "text", "text": "on child"}]}),
    )
    .await;
    let (prompt3, _) = drive_until_reply(&mut h, &mut c, 6, &server, |c, call| {
        if call["method"] == "session.submit" {
            let ev = input(&call, "mine-3", 2);
            c.ok(&call, inserted(&call, ev.clone()));
            c.event("child", ev);
            c.event("child", terminal("mine-3", 3, "applied"));
            return true;
        }
        false
    })
    .await;
    assert_eq!(prompt3["result"]["messageId"], "mine-3");

    c.event("child", turn("own-3", 4, None));
    c.event("child", consumed_event(5, "mine-3"));
    c.event("child", turn("own-3", 6, Some("done")));
    loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                if call["method"] == "session.suggestion.request" {
                    assert_eq!(call["params"]["turnId"], "own-3");
                    c.ok(&call, json!({"accepted": true}));
                    c.frames.send(suggestion_notice("own-3", "offer", Some("Before resume?"))).unwrap();
                } else {
                    assert!(server.answer_call(&c, &call), "unexpected call: {call}");
                }
            }
            frame = h.frame() => {
                if frame["method"] == "_lody/session/prompt_suggestion" {
                    assert_eq!(frame["params"]["result"]["text"], "Before resume?");
                    break;
                }
            }
        }
    }

    h.request(
        7,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    let (resumed, frames) = drive_until_reply(&mut h, &mut c, 7, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => {
                c.ok(&call, json!({"sequence": 6}));
                true
            }
            "session.branches" => {
                c.ok(
                    &call,
                    json!({"defaultBranchId": "child", "branches": [{"branchId": "child", "head": 6, "state": "open"}]}),
                );
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(resumed["result"].is_object());
    assert!(
        frames.iter().any(|f| {
            f["method"] == "_lody/session/prompt_suggestion"
                && f["params"]["sourceTurnId"] == "own-3"
                && f["params"]["result"].get("text") == Some(&Value::Null)
        }),
        "resume must clear shown suggestion: {frames:?}"
    );

    h.request(
        8,
        "session/prompt",
        json!({"sessionId": "session", "prompt": [{"type": "text", "text": "busy turn"}]}),
    )
    .await;
    let (prompt4, _) = drive_until_reply(&mut h, &mut c, 8, &server, |c, call| {
        if call["method"] == "session.submit" {
            let ev = input(&call, "mine-4", 7);
            c.ok(&call, inserted(&call, ev.clone()));
            c.event("child", ev);
            c.event("child", terminal("mine-4", 8, "applied"));
            return true;
        }
        false
    })
    .await;
    assert_eq!(prompt4["result"]["messageId"], "mine-4");

    c.event("child", turn("own-4", 9, None));
    c.event("child", consumed_event(10, "mine-4"));
    h.request(
        9,
        "session/prompt",
        json!({"sessionId": "session", "prompt": [{"type": "text", "text": "queued"}]}),
    )
    .await;
    let held_submit = loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        if call["method"] == "session.submit" {
            break call;
        }
        assert!(server.answer_call(&c, &call), "unexpected call: {call}");
    };
    c.event("child", turn("own-4", 11, Some("done")));
    h.request(10, "session/list", json!({})).await;
    let (list, _) = drive_until_reply(&mut h, &mut c, 10, &server, |c, call| {
        assert_ne!(
            call["method"], "session.suggestion.request",
            "queued prompt must suppress suggestion"
        );
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    let ev = input(&held_submit, "mine-5", 12);
    c.ok(&held_submit, inserted(&held_submit, ev.clone()));
    c.event("child", ev);
    c.event("child", terminal("mine-5", 13, "applied"));
    let (prompt5, _) = drive_until_reply(&mut h, &mut c, 9, &server, |_, _| false).await;
    assert_eq!(prompt5["result"]["messageId"], "mine-5");

    c.frames.send(json!("fixture")).unwrap();
    let mut history_done = false;
    while !history_done {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(
            call["method"], "session.suggestion.request",
            "reconnect history replay must not request suggestion"
        );
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => c.ok(&call, json!({"sequence": 16})),
            "session.branches" => c.ok(
                &call,
                json!({"defaultBranchId": "child", "branches": [{"branchId": "child", "head": 16, "state": "open"}]}),
            ),
            "session.history" => {
                c.ok(
                    &call,
                    page(
                        16,
                        json!([
                            turn("reconnect-turn", 14, None),
                            consumed_event(15, "mine-5"),
                            turn("reconnect-turn", 16, Some("done"))
                        ]),
                    ),
                );
                history_done = true;
            }
            _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
        }
    }
    h.request(11, "session/list", json!({})).await;
    let (list, _) = drive_until_reply(&mut h, &mut c, 11, &server, |c, call| {
        assert_ne!(
            call["method"], "session.suggestion.request",
            "reconnect catch-up turn end must not request suggestion"
        );
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    h.finish().await;
}

async fn open_declared_ext() -> (Harness, Controls, ExtServer) {
    let server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(
        Some(json!({"lody": {"promptSuggestions": {"version": 1}}})),
        false,
        &server,
    )
    .await;
    let (reply, _) = open_new_ext(&mut h, &mut c, 2, &server).await;
    assert!(reply["result"].is_object(), "{reply}");
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    (h, c, server)
}

fn single_branch_directory(seq: u64) -> Value {
    json!({"defaultBranchId": "main", "branches": [{"branchId": "main", "head": seq, "state": "open"}]})
}

async fn start_live_resume_to_goal(h: &mut Harness, c: &mut Controls, seq: u64) -> Value {
    h.request(
        3,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence": seq})).await;
    c.answer("session.branches", single_branch_directory(seq))
        .await;
    c.call("session.goal.get").await
}

fn model_start_event(turn_id: &str, seq: u64) -> Value {
    json!({
        "id": format!("model-{seq}"),
        "sequence": seq,
        "create_at": 1,
        "type": "step",
        "name": "model-start",
        "data": {"turn_id": turn_id, "request_id": format!("r{seq}")}
    })
}

#[tokio::test]
async fn v2_stalled_goal_read_times_out_without_blocking_resume_or_prompt() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    let _stalled = start_live_resume_to_goal(&mut h, &mut c, 0).await;
    h.request(
        4,
        "session/prompt",
        json!({"sessionId": "session", "prompt": [{"type": "text", "text": "hello"}]}),
    )
    .await;
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 0,
        "goal": {"objective": "After timeout", "status": {"kind": "active"}, "evaluator": false}
    })));
    let (resumed, before_reply) = tokio::time::timeout(
        Duration::from_secs(30),
        drive_until_reply(&mut h, &mut c, 3, &server, |_, _| false),
    )
    .await
    .expect("resume must finish once optional goal read times out");
    assert!(resumed["result"].is_object(), "{resumed}");
    assert!(
        !before_reply.iter().any(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        }),
        "timed-out goal read must not emit fake null before reply: {before_reply:?}"
    );
    let (prompt_reply, during_prompt) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        if call["method"] == "session.submit" {
            let ev = input(&call, "queued", 1);
            c.ok(&call, inserted(&call, ev.clone()));
            c.event("main", ev);
            c.event("main", terminal("queued", 2, "applied"));
            return true;
        }
        false
    })
    .await;
    assert_eq!(prompt_reply["result"]["messageId"], "queued");
    if !during_prompt
        .iter()
        .any(|f| f["params"]["update"]["_meta"]["ai.lody/goal"]["objective"] == "After timeout")
    {
        let (goal_frame, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        })
        .await;
        assert_eq!(
            goal_frame["params"]["update"]["_meta"]["ai.lody/goal"]["objective"],
            "After timeout"
        );
    }
    h.finish().await;
}

#[tokio::test]
async fn v2_stalled_goal_read_times_out_on_session_new() {
    let mut server = ExtServer {
        goal: None,
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(
        Some(json!({"ai.lody/goal": {"version": 1}})),
        false,
        &server,
    )
    .await;
    let mut held_goal = None;
    h.request(2, "session/new", json!({"cwd": "/tmp"})).await;
    let (opened, _) = tokio::time::timeout(
        Duration::from_secs(30),
        drive_until_reply(&mut h, &mut c, 2, &server, |c, call| {
            match call["method"].as_str().unwrap_or_default() {
                "session.create" => {
                    c.ok(&call, json!({"sessionId": "session"}));
                    true
                }
                "session.attach" => {
                    c.ok(
                        &call,
                        json!({"sequence": 0, "model": {"providerId": "p1", "modelId": "shared"}}),
                    );
                    true
                }
                "session.branches" => {
                    c.ok(&call, single_branch_directory(0));
                    true
                }
                "session.history" => {
                    c.ok(&call, page(0, json!([])));
                    true
                }
                "session.turn.get" => {
                    c.ok(
                        &call,
                        json!({"branchId": "main", "through": 0, "turn": null}),
                    );
                    true
                }
                "session.goal.get" if held_goal.is_none() => {
                    held_goal = Some(call);
                    true
                }
                _ => false,
            }
        }),
    )
    .await
    .expect("session/new must finish once optional goal read times out");
    assert!(opened["result"]["sessionId"].is_string(), "{opened}");
    assert!(held_goal.is_some());
    server.goal = Some(Ok(json!({"branchId": "main", "through": 0, "goal": null})));
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    h.finish().await;
}

#[tokio::test]
async fn v2_resume_and_cancel_reconcile_goal_updated_during_preparation() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    let snapshot = start_live_resume_to_goal(&mut h, &mut c, 0).await;
    c.event(
        "main",
        goal_input(
            1,
            "<dim-goal kind=\"state\" status=\"active\">New</dim-goal>",
        ),
    );
    c.frames
        .send(title_notice(1, Some("New title"), Some("manual")))
        .unwrap();
    c.ok(
        &snapshot,
        json!({"branchId": "main", "through": 0, "goal": null}),
    );
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 1,
        "goal": {"objective": "New", "status": {"kind": "active"}, "evaluator": false}
    })));
    let (reply, frames) = drive_until_reply(&mut h, &mut c, 3, &server, |_, _| false).await;
    assert!(reply["result"].is_object(), "{reply}");
    assert!(
        frames
            .iter()
            .any(|f| f["params"]["update"]["title"] == "New title"),
        "{frames:?}"
    );
    let (goal_frame, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
            && f["params"]["update"]["_meta"]["ai.lody/goal"]["objective"] == "New"
    })
    .await;
    assert!(goal_frame["params"]["update"].get("title").is_none());

    h.request(
        4,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    let stalled = loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => c.ok(&call, json!({"sequence": 1})),
            "session.branches" => c.ok(&call, single_branch_directory(1)),
            "session.goal.get" => break call,
            _ => assert!(server.answer_call(&c, &call), "{call}"),
        }
    };
    c.event(
        "main",
        goal_input(2, "<dim-goal kind=\"state\" status=\"cleared\"></dim-goal>"),
    );
    server.goal = Some(Ok(json!({"branchId": "main", "through": 2, "goal": null})));
    h.cancel_request(4).await;
    let (cancelled, during_cancel) =
        drive_until_reply(&mut h, &mut c, 4, &server, |_, _| false).await;
    assert!(cancelled["error"].is_object(), "{cancelled}");
    drop(stalled);
    if !during_cancel.iter().any(|f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
            && f["params"]["update"]["_meta"].get("ai.lody/goal") == Some(&Value::Null)
    }) {
        let (cleared, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal") == Some(&Value::Null)
        })
        .await;
        assert!(cleared["params"]["update"].get("title").is_none());
    }
    h.finish().await;
}

#[tokio::test]
async fn v2_rate_limits_emit_completed_read_and_refresh_after_settle() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    c.event("main", turn("t", 1, None));
    c.event("main", turn("t", 2, Some("done")));
    let in_flight = loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        if call["method"] == "account.usage" {
            break call;
        }
        assert!(server.answer_call(&c, &call), "{call}");
    };
    h.request(
        3,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp", "replayFrom": {"type": "start"}}),
    )
    .await;
    let attach = loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        if call["method"] == "session.attach" {
            break call;
        }
        assert!(server.answer_call(&c, &call), "{call}");
    };
    c.ok(&in_flight, rate_limit_usage(45));
    let (during_replay, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["method"] == "_lody/rate_limits/update"
    })
    .await;
    assert_eq!(
        during_replay["params"]["rateLimits"][0]["windows"][0]["usedPercent"],
        45.0
    );

    server.rate_usage = 61;
    c.ok(
        &attach,
        json!({"sequence": 2, "model": {"providerId": "p1", "modelId": "shared"}}),
    );
    let (reply, _) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| match call["method"]
        .as_str()
        .unwrap_or_default()
    {
        "session.branches" => {
            c.ok(&call, single_branch_directory(2));
            true
        }
        "session.history" => {
            c.ok(&call, page(2, json!([])));
            true
        }
        _ => false,
    })
    .await;
    assert!(reply["result"].is_object(), "{reply}");
    let (refreshed, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["method"] == "_lody/rate_limits/update"
    })
    .await;
    assert_eq!(
        refreshed["params"]["rateLimits"][0]["windows"][0]["usedPercent"],
        61.0
    );

    c.event("main", turn("work", 3, None));
    h.state("running").await;
    h.request(
        5,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    let snapshot = loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => c.ok(&call, json!({"sequence": 3})),
            "session.branches" => c.ok(&call, single_branch_directory(3)),
            "session.goal.get" => break call,
            _ => assert!(server.answer_call(&c, &call), "{call}"),
        }
    };
    c.event("main", turn("work", 4, Some("done")));
    server.rate_usage = 77;
    c.ok(
        &snapshot,
        json!({"branchId": "main", "through": 4, "goal": null}),
    );
    let (resumed, _) = drive_until_reply(&mut h, &mut c, 5, &server, |_, _| false).await;
    assert!(resumed["result"].is_object(), "{resumed}");
    let (after_resume, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["method"] == "_lody/rate_limits/update"
    })
    .await;
    assert_eq!(
        after_resume["params"]["rateLimits"][0]["windows"][0]["usedPercent"],
        77.0
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_steered_input_after_model_start_does_not_claim_foreign_turn_suggestion() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    c.event(
        "main",
        input(
            &json!({"params": {"submissionId": "other-client"}}),
            "foreign",
            1,
        ),
    );
    c.event("main", terminal("foreign", 2, "applied"));
    c.event("main", turn("foreign-turn", 3, None));
    c.event("main", consumed_event(4, "foreign"));
    c.event("main", model_start_event("foreign-turn", 5));
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["state"] == "running"
    })
    .await;

    h.unkeyed(4, "mine").await;
    c.queued("mine", 6).await;
    c.event("main", replaced("mine", "steered", 7));
    let mut steer = input(
        &json!({"params": {"submissionId": "other-client"}}),
        "steered",
        8,
    );
    steer["data"]["mode"] = json!("steer");
    c.event("main", steer);
    c.event("main", terminal("steered", 9, "applied"));
    assert_eq!(h.reply(4).await["result"]["messageId"], "steered");
    server.goal = Some(Ok(json!({"branchId": "main", "through": 9, "goal": null})));
    h.request(5, "session/list", json!({})).await;
    let (sync, _) = drive_until_reply(&mut h, &mut c, 5, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(sync["result"]["sessions"].is_array(), "{sync}");

    c.event("main", consumed_event(10, "steered"));
    c.event("main", model_start_event("foreign-turn", 11));
    c.event("main", turn("foreign-turn", 12, Some("done")));

    h.request(6, "session/list", json!({})).await;
    let (list, _) = drive_until_reply(&mut h, &mut c, 6, &server, |c, call| {
        assert_ne!(
            call["method"], "session.suggestion.request",
            "steered input after first model start must not claim foreign turn"
        );
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    h.finish().await;
}

#[derive(Clone, Copy, Default)]
struct DeclaredFlags {
    session_title: bool,
    model_capabilities: bool,
    rate_limits: bool,
    goal: bool,
    usage: bool,
    suggestions: bool,
    elicitation: bool,
}

async fn verify_declaration_isolation(meta: Value, expected: DeclaredFlags) {
    let mut server = ExtServer {
        goal: Some(Ok(json!({
            "branchId": "main",
            "through": 0,
            "goal": null
        }))),
        ..Default::default()
    };
    let (mut h, mut c, init) = init_ext(Some(meta.clone()), true, &server).await;

    let mut expected_init = serde_json::Map::new();
    if expected.session_title {
        expected_init.insert("ai.lody/session_title".into(), json!({"version": 1}));
    }
    if expected.usage {
        expected_init.insert("ai.lody/usage".into(), json!({"version": 1}));
    }
    if expected.rate_limits {
        expected_init.insert(
            "ai.lody/rate_limits".into(),
            json!({"version": 1, "query": true}),
        );
    }
    if expected.suggestions {
        expected_init.insert("ai.lody/prompt_suggestions".into(), json!({"version": 1}));
    }
    if expected_init.is_empty() {
        assert!(
            init["result"]["capabilities"].get("_meta").is_none(),
            "meta={meta}: {init}"
        );
    } else {
        assert_eq!(
            init["result"]["capabilities"]["_meta"],
            Value::Object(expected_init),
            "meta={meta}: {init}"
        );
    }

    h.request(2, "session/options", json!({"cwd": "/tmp"}))
        .await;
    let (opts, _) = drive_until_reply(&mut h, &mut c, 2, &server, |_, _| false).await;
    assert_eq!(
        opts["result"]
            .get("_meta")
            .and_then(|m| m.get("ai.lody/model_capabilities"))
            .is_some(),
        expected.model_capabilities,
        "options meta={meta}: {opts}"
    );

    let (opened, _) = open_new_ext(&mut h, &mut c, 3, &server).await;
    assert_eq!(
        opened["result"]
            .get("_meta")
            .and_then(|m| m.get("ai.lody/model_capabilities"))
            .is_some(),
        expected.model_capabilities,
        "new meta={meta}: {opened}"
    );
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;

    h.request(4, "_lody/rate_limits/get", json!({})).await;
    let (limits, _) = drive_until_reply(&mut h, &mut c, 4, &server, |_, _| false).await;
    if expected.rate_limits {
        assert!(limits["result"]["rateLimits"].is_array(), "{limits}");
    } else {
        assert_eq!(limits["error"]["code"], -32601, "meta={meta}: {limits}");
    }

    c.frames
        .send(title_notice(1, Some("Live Title"), Some("manual")))
        .unwrap();
    let (title_frame, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
            && f["params"]["update"]["title"] == "Live Title"
    })
    .await;
    if expected.session_title {
        assert_eq!(
            title_frame["params"]["update"]["_meta"]["ai.lody/title_source"],
            "explicit"
        );
    } else {
        assert!(
            title_frame["params"]["update"].get("_meta").is_none(),
            "meta={meta}: {title_frame}"
        );
    }

    h.request(
        5,
        "session/prompt",
        json!({"sessionId": "session", "prompt": [{"type": "text", "text": "go"}]}),
    )
    .await;
    let (prompt, _) = drive_until_reply(&mut h, &mut c, 5, &server, |c, call| {
        if call["method"] == "session.submit" {
            let ev = input(&call, "mine-1", 1);
            c.ok(&call, inserted(&call, ev.clone()));
            c.event("main", ev);
            c.event("main", terminal("mine-1", 2, "applied"));
            return true;
        }
        false
    })
    .await;
    assert_eq!(prompt["result"]["messageId"], "mine-1");

    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 9,
        "goal": {"objective": "Live Goal", "status": {"kind": "paused", "reason": "user"}, "evaluator": false}
    })));
    c.event(
        "main",
        goal_input(
            3,
            "<dim-goal kind=\"state\" status=\"paused\">Live Goal</dim-goal>",
        ),
    );
    let mut saw_goal_read = false;
    h.request(6, "session/list", json!({})).await;
    let (list, mut goal_frames) =
        drive_until_reply(&mut h, &mut c, 6, &server, |c, call| {
            match call["method"].as_str().unwrap_or_default() {
                "session.goal.get" => {
                    saw_goal_read = true;
                    false
                }
                "session.list" => {
                    c.ok(&call, json!([]));
                    true
                }
                _ => false,
            }
        })
        .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    if expected.goal
        && !goal_frames.iter().any(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        })
    {
        let (f, extra) = drive_until_frame(&mut h, &mut c, &server, |f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        })
        .await;
        goal_frames.extend(extra);
        goal_frames.push(f);
    }
    assert_eq!(saw_goal_read, expected.goal, "meta={meta}");
    assert_eq!(
        goal_frames.iter().any(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        }),
        expected.goal,
        "meta={meta}: {goal_frames:?}"
    );

    c.event("main", turn("own", 4, None));
    c.event("main", consumed_event(5, "mine-1"));
    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "session.event",
            "params": {
                "sessionId": "session",
                "branchId": "main",
                "event": {
                    "id": "u6",
                    "sequence": 6,
                    "create_at": 1,
                    "type": "model",
                    "name": "usage",
                    "data": {
                        "turn_id": "own",
                        "request_id": "r6",
                        "usage": {
                            "promptTokens": 11,
                            "completionTokens": 2,
                            "totalTokens": 13,
                            "cacheReadTokens": 1
                        }
                    }
                },
                "usageSource": {"providerId": "p1", "modelId": "shared", "checked": true}
            }
        }))
        .unwrap();
    c.event(
        "main",
        json!({
            "id": "e7",
            "sequence": 7,
            "create_at": 1,
            "type": "step",
            "name": "model-output-end",
            "data": {
                "turn_id": "own",
                "request_id": "r6",
                "status": "completed",
                "finish_reason": "end_turn"
            }
        }),
    );
    c.event("main", turn("own", 8, Some("done")));

    let mut saw_suggestion_req = false;
    let mut live_frames = Vec::new();
    let mut saw_end_turn = false;
    while !saw_end_turn {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                if call["method"] == "session.suggestion.request" {
                    saw_suggestion_req = true;
                    c.ok(&call, json!({"accepted": true}));
                    c.frames
                        .send(suggestion_notice("own", "offer", Some("Next?")))
                        .unwrap();
                } else {
                    assert!(server.answer_call(&c, &call), "unexpected call: {call}");
                }
            }
            frame = h.frame() => {
                if frame["params"]["update"]["sessionUpdate"] == "state_update"
                    && frame["params"]["update"]["stopReason"] == "end_turn"
                {
                    saw_end_turn = true;
                }
                live_frames.push(frame);
            }
        }
    }
    h.request(7, "session/list", json!({})).await;
    let (list, more_frames) = drive_until_reply(&mut h, &mut c, 7, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.suggestion.request" => {
                saw_suggestion_req = true;
                c.ok(&call, json!({"accepted": true}));
                c.frames
                    .send(suggestion_notice("own", "offer", Some("Next?")))
                    .unwrap();
                true
            }
            "session.list" => {
                c.ok(&call, json!([]));
                true
            }
            _ => false,
        }
    })
    .await;
    live_frames.extend(more_frames);
    assert!(list["result"]["sessions"].is_array(), "{list}");
    if expected.rate_limits
        && !live_frames
            .iter()
            .any(|f| f["method"] == "_lody/rate_limits/update")
    {
        let (f, extra) = drive_until_frame(&mut h, &mut c, &server, |f| {
            f["method"] == "_lody/rate_limits/update"
        })
        .await;
        live_frames.extend(extra);
        live_frames.push(f);
    }
    if expected.suggestions
        && !live_frames
            .iter()
            .any(|f| f["method"] == "_lody/session/prompt_suggestion")
    {
        let (f, extra) = drive_until_frame(&mut h, &mut c, &server, |f| {
            f["method"] == "_lody/session/prompt_suggestion"
        })
        .await;
        live_frames.extend(extra);
        live_frames.push(f);
    }

    assert_eq!(saw_suggestion_req, expected.suggestions, "meta={meta}");
    assert_eq!(
        live_frames
            .iter()
            .any(|f| f["method"] == "_lody/session/usage_update"),
        expected.usage,
        "meta={meta}: {live_frames:?}"
    );
    assert_eq!(
        live_frames
            .iter()
            .any(|f| f["method"] == "_lody/rate_limits/update"),
        expected.rate_limits,
        "meta={meta}: {live_frames:?}"
    );
    assert_eq!(
        live_frames
            .iter()
            .any(|f| f["method"] == "_lody/session/prompt_suggestion"),
        expected.suggestions,
        "meta={meta}: {live_frames:?}"
    );

    c.event("main", ask_user_event(9, "q1"));
    let (elicit, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["method"] == "elicitation/create"
    })
    .await;
    assert_eq!(
        elicit["params"]
            .get("_meta")
            .and_then(|m| m.get("ai.lody/elicitation"))
            .is_some(),
        expected.elicitation,
        "meta={meta}: {elicit}"
    );

    h.request(
        8,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp", "replayFrom": {"type": "start"}}),
    )
    .await;
    let mut replay_goal_read = false;
    let (resumed, replay_frames) = drive_until_reply(&mut h, &mut c, 8, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => {
                c.ok(
                    &call,
                    json!({
                        "sequence": 9,
                        "title": "Replayed Title",
                        "titleRevision": 2,
                        "titleSource": "auto",
                        "model": {"providerId": "p1", "modelId": "shared"}
                    }),
                );
                true
            }
            "session.branches" => {
                c.ok(&call, single_branch_directory(9));
                true
            }
            "session.history" => {
                c.ok(&call, page(9, json!([])));
                true
            }
            "session.goal.get" => {
                replay_goal_read = true;
                false
            }
            _ => false,
        }
    })
    .await;
    assert_eq!(
        resumed["result"]
            .get("_meta")
            .and_then(|m| m.get("ai.lody/model_capabilities"))
            .is_some(),
        expected.model_capabilities,
        "resume meta={meta}: {resumed}"
    );
    assert_eq!(replay_goal_read, expected.goal, "replay meta={meta}");
    let replay_title = replay_frames
        .iter()
        .find(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["title"] == "Replayed Title"
        })
        .expect("replayed title sent");
    if expected.session_title {
        assert_eq!(
            replay_title["params"]["update"]["_meta"]["ai.lody/title_source"],
            "generated"
        );
    } else {
        assert!(
            replay_title["params"]["update"].get("_meta").is_none(),
            "replay meta={meta}: {replay_title}"
        );
    }
    assert_eq!(
        replay_frames.iter().any(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        }),
        expected.goal,
        "replay meta={meta}: {replay_frames:?}"
    );
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    h.finish().await;
}

#[tokio::test]
async fn v2_single_key_and_unknown_declarations_isolate_handshake_live_and_replay() {
    let cases = [
        (
            json!({"ai.lody/session_title": {"version": 1}}),
            DeclaredFlags {
                session_title: true,
                ..Default::default()
            },
        ),
        (
            json!({"ai.lody/model_capabilities": {"version": 1}}),
            DeclaredFlags {
                model_capabilities: true,
                ..Default::default()
            },
        ),
        (
            json!({"ai.lody/rate_limits": {"version": 1}}),
            DeclaredFlags {
                rate_limits: true,
                ..Default::default()
            },
        ),
        (
            json!({"ai.lody/goal": {"version": 1}}),
            DeclaredFlags {
                goal: true,
                ..Default::default()
            },
        ),
        (
            json!({"ai.lody/usage": {"version": 1}}),
            DeclaredFlags {
                usage: true,
                ..Default::default()
            },
        ),
        (
            json!({"ai.lody/prompt_suggestions": {"version": 1}}),
            DeclaredFlags {
                suggestions: true,
                ..Default::default()
            },
        ),
        (
            json!({"ai.lody/elicitation": {"version": 1}}),
            DeclaredFlags {
                elicitation: true,
                ..Default::default()
            },
        ),
        (
            json!({"ai.lody/future_feature": {"version": 1}}),
            DeclaredFlags::default(),
        ),
        (
            json!({
                "ai.lody/session_title": {"version": 1},
                "ai.lody/elicitation": {"version": 1},
                "lody": {"promptSuggestions": {"version": 1}},
            }),
            DeclaredFlags {
                session_title: true,
                model_capabilities: true,
                rate_limits: true,
                goal: true,
                usage: true,
                suggestions: true,
                elicitation: true,
            },
        ),
        (
            json!({
                "ai.lody/session_title": {"version": 2},
                "lody": {
                    "sessionTitle": {"version": 1},
                    "rateLimits": {"version": 2},
                },
            }),
            DeclaredFlags {
                model_capabilities: true,
                goal: true,
                usage: true,
                ..Default::default()
            },
        ),
    ];
    for (meta, expected) in cases {
        verify_declaration_isolation(meta, expected).await;
    }
}

#[tokio::test]
async fn v2_stale_usage_read_across_close_and_resume_does_not_revert_or_drop_refresh() {
    let server = ExtServer {
        usage: None,
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(None, false, &server).await;

    let (opened, _) = open_new_ext(&mut h, &mut c, 2, &server).await;
    assert!(opened["result"]["sessionId"].is_string(), "{opened}");
    let stale_idle = c.call("session.context.usage").await;

    h.request(3, "session/close", json!({"sessionId": "session"}))
        .await;
    let (closed, _) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| match call["method"]
        .as_str()
        .unwrap_or_default()
    {
        "session.branches" => {
            c.ok(&call, single_branch_directory(0));
            true
        }
        "session.summaries" | "session.list" => {
            c.ok(
                &call,
                json!([{"sessionId": "session", "attachedClients": 1}]),
            );
            true
        }
        "session.stop" | "session.idle" | "session.close" => {
            c.ok(&call, json!({}));
            true
        }
        _ => false,
    })
    .await;
    assert!(closed["result"].is_object(), "{closed}");

    h.request(
        4,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    let (resumed, _) =
        drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
            match call["method"].as_str().unwrap_or_default() {
                "session.attach" => {
                    c.ok(
                        &call,
                        json!({"sequence": 0, "model": {"providerId": "p1", "modelId": "shared"}}),
                    );
                    true
                }
                "session.branches" => {
                    c.ok(&call, single_branch_directory(0));
                    true
                }
                "session.turn.get" => {
                    c.ok(
                        &call,
                        json!({"branchId": "main", "through": 0, "turn": null}),
                    );
                    true
                }
                _ => false,
            }
        })
        .await;
    assert!(resumed["result"].is_object(), "{resumed}");

    let fresh_first = c.call("session.context.usage").await;
    c.ok(
        &fresh_first,
        json!({"estimatedInputTokens": 500.0, "contextWindow": 1000.0}),
    );
    let (first_update, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    assert_eq!(first_update["params"]["update"]["used"], 500);

    c.ok(
        &stale_idle,
        json!({"estimatedInputTokens": 111.0, "contextWindow": 1000.0}),
    );
    h.request(5, "session/list", json!({})).await;
    let (list, after_stale_idle) = drive_until_reply(&mut h, &mut c, 5, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    assert!(
        !after_stale_idle
            .iter()
            .any(|f| f["params"]["update"]["sessionUpdate"] == "usage_update"),
        "stale read from closed incarnation must not revert usage: {after_stale_idle:?}"
    );

    c.event("main", turn("t1", 1, Some("done")));
    let stale_busy = c.call("session.context.usage").await;

    h.request(6, "session/close", json!({"sessionId": "session"}))
        .await;
    let (closed, _) = drive_until_reply(&mut h, &mut c, 6, &server, |c, call| match call["method"]
        .as_str()
        .unwrap_or_default()
    {
        "session.branches" => {
            c.ok(&call, single_branch_directory(1));
            true
        }
        "session.summaries" | "session.list" => {
            c.ok(
                &call,
                json!([{"sessionId": "session", "attachedClients": 1}]),
            );
            true
        }
        "session.stop" | "session.idle" | "session.close" => {
            c.ok(&call, json!({}));
            true
        }
        _ => false,
    })
    .await;
    assert!(closed["result"].is_object(), "{closed}");

    h.request(
        7,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    let (resumed, _) =
        drive_until_reply(&mut h, &mut c, 7, &server, |c, call| {
            match call["method"].as_str().unwrap_or_default() {
                "session.attach" => {
                    c.ok(
                        &call,
                        json!({"sequence": 1, "model": {"providerId": "p1", "modelId": "shared"}}),
                    );
                    true
                }
                "session.branches" => {
                    c.ok(&call, single_branch_directory(1));
                    true
                }
                "session.turn.get" => {
                    c.ok(
                        &call,
                        json!({"branchId": "main", "through": 1, "turn": null}),
                    );
                    true
                }
                "session.history" => {
                    c.ok(&call, page(1, json!([])));
                    true
                }
                _ => false,
            }
        })
        .await;
    assert!(resumed["result"].is_object(), "{resumed}");

    let new_in_flight = c.call("session.context.usage").await;
    c.event("main", turn("t2", 2, Some("done")));
    let (end_frame, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "state_update"
            && f["params"]["update"]["stopReason"] == "end_turn"
    })
    .await;
    assert_eq!(end_frame["params"]["update"]["stopReason"], "end_turn");

    c.ok(
        &stale_busy,
        json!({"estimatedInputTokens": 222.0, "contextWindow": 1000.0}),
    );
    h.request(8, "session/list", json!({})).await;
    let (list, after_stale_busy) = drive_until_reply(&mut h, &mut c, 8, &server, |c, call| {
        assert_ne!(
            call["method"], "session.context.usage",
            "stale read must not clear usage_pending or start queued refresh early"
        );
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    assert!(
        !after_stale_busy
            .iter()
            .any(|f| f["params"]["update"]["sessionUpdate"] == "usage_update"),
        "stale read must not emit usage while new read is in flight: {after_stale_busy:?}"
    );

    c.ok(
        &new_in_flight,
        json!({"estimatedInputTokens": 600.0, "contextWindow": 1000.0}),
    );
    let (fresh_update, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    assert_eq!(fresh_update["params"]["update"]["used"], 600);

    let queued_followup =
        tokio::time::timeout(Duration::from_secs(30), c.call("session.context.usage"))
            .await
            .expect("queued usage_again refresh must still run after stale read was ignored");
    c.ok(
        &queued_followup,
        json!({"estimatedInputTokens": 700.0, "contextWindow": 1000.0}),
    );
    let (followup_update, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    assert_eq!(followup_update["params"]["update"]["used"], 700);
    h.finish().await;
}

#[tokio::test]
async fn v2_cold_resume_clears_unconfigured_usage_and_null_goal_while_new_session_stays_silent() {
    for replay in [false, true] {
        let server = ExtServer {
            usage: Some(Err("context_not_configured")),
            goal: Some(Ok(json!({"branchId": "main", "through": 0, "goal": null}))),
            ..Default::default()
        };
        let (mut h, mut c, _) = init_ext(
            Some(json!({"ai.lody/goal": {"version": 1}})),
            false,
            &server,
        )
        .await;
        let mut resume_params = json!({"sessionId": "session", "cwd": "/tmp"});
        if replay {
            resume_params["replayFrom"] = json!({"type": "start"});
        }
        h.request(2, "session/resume", resume_params).await;
        let (resumed, before_reply) = drive_until_reply(&mut h, &mut c, 2, &server, |c, call| {
            match call["method"].as_str().unwrap_or_default() {
                "session.attach" => {
                    c.ok(&call, json!({"sequence": 0}));
                    true
                }
                "session.branches" => {
                    c.ok(&call, single_branch_directory(0));
                    true
                }
                "session.turn.get" => {
                    c.ok(
                        &call,
                        json!({"branchId": "main", "through": 0, "turn": null}),
                    );
                    true
                }
                "session.history" => {
                    c.ok(&call, page(0, json!([])));
                    true
                }
                _ => false,
            }
        })
        .await;
        assert!(resumed["result"].is_object(), "replay={replay}: {resumed}");
        let goal_frames: Vec<_> = before_reply
            .iter()
            .filter(|f| {
                f["params"]["update"]["sessionUpdate"] == "session_info_update"
                    && f["params"]["update"]["_meta"].get("ai.lody/goal") == Some(&Value::Null)
            })
            .collect();
        assert_eq!(
            goal_frames.len(),
            1,
            "cold resume (replay={replay}) must clear goal with null: {before_reply:?}"
        );
        assert!(goal_frames[0]["params"]["update"].get("title").is_none());

        let (cleared, _) = tokio::time::timeout(
            Duration::from_secs(30),
            drive_until_frame(&mut h, &mut c, &server, |f| {
                f["params"]["update"]["sessionUpdate"] == "usage_update"
            }),
        )
        .await
        .expect("cold resume must clear usage when context is unconfigured");
        let update = &cleared["params"]["update"];
        assert_eq!(update.get("used"), Some(&Value::Null), "{cleared}");
        assert_eq!(update.get("size"), Some(&Value::Null), "{cleared}");

        c.event("main", turn("t1", 1, Some("done")));
        h.request(3, "session/list", json!({})).await;
        let (list, after_second) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
            if call["method"] == "session.list" {
                c.ok(&call, json!([]));
                return true;
            }
            false
        })
        .await;
        assert!(list["result"]["sessions"].is_array(), "{list}");
        assert!(
            !after_second
                .iter()
                .any(|f| f["params"]["update"]["sessionUpdate"] == "usage_update"),
            "second unconfigured read (replay={replay}) must not repeat null usage: {after_second:?}"
        );
        h.finish().await;
    }

    let server = ExtServer {
        usage: Some(Err("context_read_failed")),
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(None, false, &server).await;
    h.request(
        2,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    let (resumed, _) =
        drive_until_reply(&mut h, &mut c, 2, &server, |c, call| {
            match call["method"].as_str().unwrap_or_default() {
                "session.attach" => {
                    c.ok(&call, json!({"sequence": 0}));
                    true
                }
                "session.branches" => {
                    c.ok(&call, single_branch_directory(0));
                    true
                }
                "session.turn.get" => {
                    c.ok(
                        &call,
                        json!({"branchId": "main", "through": 0, "turn": null}),
                    );
                    true
                }
                _ => false,
            }
        })
        .await;
    assert!(resumed["result"].is_object(), "{resumed}");
    h.request(3, "session/list", json!({})).await;
    let (list, after_error) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    assert!(
        !after_error
            .iter()
            .any(|f| f["params"]["update"]["sessionUpdate"] == "usage_update"),
        "non-unconfigured usage read error must not clear client reading: {after_error:?}"
    );
    h.finish().await;

    let server = ExtServer {
        usage: Some(Err("context_not_configured")),
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(None, false, &server).await;
    let (opened, during_open) = open_new_ext(&mut h, &mut c, 2, &server).await;
    assert!(opened["result"]["sessionId"].is_string(), "{opened}");
    h.request(3, "session/list", json!({})).await;
    let (list, after_open) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    assert!(
        !during_open
            .iter()
            .chain(&after_open)
            .any(|f| f["params"]["update"]["sessionUpdate"] == "usage_update"),
        "new session with unconfigured context must not emit null usage"
    );
    h.finish().await;
}
