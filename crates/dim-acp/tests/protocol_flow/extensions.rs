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
                        "permissionPolicy": {"preset": "read-only"},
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

async fn reload_ext(
    h: &mut Harness,
    c: &mut Controls,
    server: &ExtServer,
    branch: &str,
    through: u64,
) {
    h.request(
        99,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp","replayFrom":{"type":"start"}}),
    )
    .await;
    let (reply,_) = drive_until_reply(h,c,99,server,|c,call| {
        let result = match call["method"].as_str() {
            Some("session.attach") => json!({"sequence":through}),
            Some("session.branches") if branch == "main" => single_branch_directory(through),
            Some("session.branches") => json!({"defaultBranchId":branch,"branches":[
                {"branchId":"main","head":1,"state":"open"},
                {"branchId":branch,"head":through,"state":"open","parentBranchId":"main","branchPoint":1}
            ]}),
            Some("session.history") => page(call["params"]["through"].as_u64().unwrap_or(through),json!([])),
            _ => return false,
        };
        c.ok(&call,result);
        true
    }).await;
    assert!(reply["result"].is_object(), "{reply}");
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
    h.request(
        3,
        "_lody/session/goal",
        json!({"sessionId": "session", "action": "clear"}),
    )
    .await;
    let err = h.frame().await;
    assert_eq!(err["id"], 3);
    assert_eq!(err["error"]["code"], -32601, "{err}");
    drop(c);
    h.finish().await;

    let goal_cap = json!({
        "version": 1,
        "actions": ["set", "pause", "resume", "clear"],
        "controlActions": ["pause", "clear"],
        "promptActions": ["set", "pause", "resume", "clear"],
    });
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
    assert!(meta.get("ai.lody/fork_at_turn").is_none());
    assert!(meta.get("lody").is_none());
    drop(c);
    h.finish().await;

    let (h, c, init) = init_ext(
        Some(json!({
            "ai.lody/session_title": {"version": 1},
            "ai.lody/model_capabilities": {"version": 1},
            "ai.lody/rate_limits": {"version": 1},
            "ai.lody/goal": {"version": 1},
            "ai.lody/fork_at_turn": {"version": 1},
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
            "ai.lody/goal": goal_cap,
            "ai.lody/fork_at_turn": {"version": 1},
            "ai.lody/session_title": {"version": 1},
            "ai.lody/usage": {"version": 1},
            "ai.lody/rate_limits": {"version": 1, "query": true},
            "ai.lody/prompt_suggestions": {"version": 1},
        })
    );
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
            "ai.lody/goal": goal_cap,
            "ai.lody/fork_at_turn": {"version": 1},
            "ai.lody/session_title": {"version": 1},
            "ai.lody/usage": {"version": 1},
            "ai.lody/rate_limits": {"version": 1, "query": true},
            "ai.lody/prompt_suggestions": {"version": 1},
        })
    );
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
            "ai.lody/goal": goal_cap,
            "ai.lody/fork_at_turn": {"version": 1},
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
        json!({
            "ai.lody/goal": goal_cap,
            "ai.lody/fork_at_turn": {"version": 1},
            "ai.lody/usage": {"version": 1},
        })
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
async fn v2_creation_requires_a_successful_preview_with_a_permission_policy() {
    let server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(None, false, &server).await;
    for (id, code) in [(2, -32001), (3, -32603)] {
        h.request(
            id,
            "session/new",
            json!({"cwd":"/tmp","configOptions":[
                {"configId":"mode","type":"id","value":"read-only"}
            ]}),
        )
        .await;
        let (reply, _) = drive_until_reply(&mut h, &mut c, id, &server, |c, call| {
            if call["method"] != "session.model.preview" {
                return false;
            }
            if id == 2 {
                c.reject(&call, "preview_failed");
            } else {
                c.ok(
                    &call,
                    json!({"model":{"providerId":"p1","modelId":"shared"}}),
                );
            }
            true
        })
        .await;
        assert_eq!(reply["error"]["code"], code, "{reply}");
    }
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
    h.request(
        20,
        "session/options",
        json!({"cwd":"/tmp","sessionId":"saved"}),
    )
    .await;
    let (missing, _) = drive_until_reply(&mut h, &mut c, 20, &server, |_, _| false).await;
    assert_eq!(missing["error"]["code"], -32002, "{missing}");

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

    h.unkeyed(98, "on child").await;
    h.changed(98).await;
    reload_ext(&mut h, &mut c, &server, "child", 1).await;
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

#[tokio::test]
async fn v2_goal_controls_cover_set_pause_resume_clear_placeholders_and_legacy_fallback() {
    let mut server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(
        Some(json!({"ai.lody/goal": {"version": 1}})),
        false,
        &server,
    )
    .await;
    open_new_ext(&mut h, &mut c, 2, &server).await;
    h.request(3, "session/list", json!({})).await;
    let _ = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;

    for (id, meta) in [
        (
            4,
            json!({
                "ai.lody/goal_control": null,
                "lody": {"goalControl": {"version": 1, "action": "clear"}}
            }),
        ),
        (
            5,
            json!({"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "   "}}),
        ),
        (
            6,
            json!({"ai.lody/goal_control": {"version": 1, "action": "clear", "objective": "no"}}),
        ),
        (41, json!({"ai.lody/goal_control": [1, "clear", null]})),
        (42, json!({"lody": {"goalControl": [1, "clear", null]}})),
    ] {
        h.request(
            id,
            "session/prompt",
            json!({
                "sessionId": "session",
                "prompt": [{"type": "text", "text": "ordinary message"}],
                "_meta": meta
            }),
        )
        .await;
        assert_eq!(h.answer(id).await["error"]["code"], -32602, "id={id}");
    }

    for (id, params) in [
        (7, json!({"sessionId": "session", "action": "set"})),
        (8, json!({"sessionId": "session", "action": "resume"})),
        (9, json!({"sessionId": "  ", "action": "clear"})),
    ] {
        h.request(id, "_lody/session/goal", params).await;
        assert_eq!(h.answer(id).await["error"]["code"], -32602, "id={id}");
    }
    h.request(
        10,
        "_lody/session/goal",
        json!({"sessionId": "missing", "action": "pause"}),
    )
    .await;
    let missing = h.answer(10).await;
    assert_eq!(missing["error"]["code"], -32002, "{missing}");
    assert_eq!(missing["error"]["data"]["sessionId"], "missing");

    h.request(
        11,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [
                {"type": "text", "text": "FALLBACK_ONLY"},
                {"type": "image", "mimeType": "image/png", "data": "invalid"}
            ],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "Ship controls"}}
        }),
    )
    .await;
    let set_reply = h.answer(11).await;
    assert!(set_reply["result"]["messageId"].is_string(), "{set_reply}");
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 4,
        "goal": {"objective": "Ship controls", "status": {"kind": "active"}, "evaluator": false}
    })));
    let set_call = c.call("session.goal.set").await;
    assert_eq!(
        set_call["params"],
        json!({"sessionId": "session", "branchId": "main", "objective": "Ship controls"})
    );
    c.ok(&set_call, json!({"sequence": 4}));
    let read_call = c.call("session.goal.get").await;
    assert!(server.answer_call(&c, &read_call));
    let mut saw_goal = false;
    let mut saw_idle = false;
    while !saw_idle {
        let frame = h.frame().await;
        let update = &frame["params"]["update"];
        assert_ne!(
            update["sessionUpdate"], "user_message",
            "placeholder must not become user_message: {frame}"
        );
        if update["sessionUpdate"] == "session_info_update"
            && update["_meta"].get("ai.lody/goal").is_some()
        {
            assert_eq!(
                update["_meta"]["ai.lody/goal"],
                json!({"objective": "Ship controls", "status": "active"})
            );
            saw_goal = true;
        }
        if update["sessionUpdate"] == "state_update" && update["state"] == "idle" {
            assert_eq!(update["stopReason"], "end_turn");
            saw_idle = true;
        }
    }
    assert!(saw_goal);

    h.request(
        12,
        "_lody/session/goal",
        json!({"sessionId": "session", "action": "pause"}),
    )
    .await;
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 5,
        "goal": {"objective": "Ship controls", "status": {"kind": "paused", "reason": "user"}, "evaluator": false}
    })));
    let pause_call = c.call("session.goal.pause").await;
    c.ok(&pause_call, json!({"sequence": 5}));
    let (pause_reply, pause_frames) =
        drive_until_reply(&mut h, &mut c, 12, &server, |_, _| false).await;
    assert_eq!(
        pause_reply["result"]["goal"],
        json!({"objective": "Ship controls", "status": "paused", "lastReason": "user"})
    );
    assert!(pause_frames.iter().any(|f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
            && f["params"]["update"]["_meta"]["ai.lody/goal"]["status"] == "paused"
    }));

    h.request(
        13,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"lody": {"goalControl": {"version": 1, "action": "resume"}}}
        }),
    )
    .await;
    let resume_reply = h.answer(13).await;
    assert!(
        resume_reply["result"]["messageId"].is_string(),
        "{resume_reply}"
    );
    let check_call = c.call("session.goal.get").await;
    assert!(server.answer_call(&c, &check_call));
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 6,
        "goal": {"objective": "Ship controls", "status": {"kind": "active"}, "evaluator": false}
    })));
    let resume_call = c.call("session.goal.resume").await;
    c.ok(&resume_call, json!({"sequence": 6}));
    let read_call = c.call("session.goal.get").await;
    assert!(server.answer_call(&c, &read_call));
    let mut saw_active = false;
    loop {
        let frame = h.frame().await;
        let update = &frame["params"]["update"];
        assert_ne!(update["sessionUpdate"], "user_message", "{frame}");
        if update["sessionUpdate"] == "session_info_update"
            && update["_meta"]["ai.lody/goal"]["status"] == "active"
        {
            saw_active = true;
        }
        if update["sessionUpdate"] == "state_update" && update["state"] == "idle" {
            assert_eq!(update["stopReason"], "end_turn");
            break;
        }
    }
    assert!(saw_active);

    h.request(
        14,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [{"type": "text", "text": "FALLBACK_ONLY"}],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "clear"}}
        }),
    )
    .await;
    let clear_reply = h.answer(14).await;
    assert!(
        clear_reply["result"]["messageId"].is_string(),
        "{clear_reply}"
    );
    server.goal = Some(Ok(json!({"branchId": "main", "through": 7, "goal": null})));
    let clear_call = c.call("session.goal.clear").await;
    c.ok(&clear_call, json!({"sequence": 7}));
    let read_call = c.call("session.goal.get").await;
    assert!(server.answer_call(&c, &read_call));
    let mut saw_null = false;
    loop {
        let frame = h.frame().await;
        let update = &frame["params"]["update"];
        assert_ne!(update["sessionUpdate"], "user_message", "{frame}");
        if update["sessionUpdate"] == "session_info_update"
            && update["_meta"].get("ai.lody/goal") == Some(&Value::Null)
        {
            saw_null = true;
        }
        if update["sessionUpdate"] == "state_update" && update["state"] == "idle" {
            assert_eq!(update["stopReason"], "end_turn");
            break;
        }
    }
    assert!(saw_null);

    h.request(
        15,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "resume"}}
        }),
    )
    .await;
    assert!(h.answer(15).await["result"]["messageId"].is_string());
    let check_call = c.call("session.goal.get").await;
    assert!(server.answer_call(&c, &check_call));
    loop {
        let frame = h.frame().await;
        let update = &frame["params"]["update"];
        if update["sessionUpdate"] == "state_update" && update["state"] == "idle" {
            assert_eq!(update["stopReason"], "error", "{update}");
            break;
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn v2_goal_control_queues_cancels_before_dispatch_deduplicates_and_runs_while_busy() {
    let mut server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(
        Some(json!({"ai.lody/goal": {"version": 1}})),
        false,
        &server,
    )
    .await;
    open_new_ext(&mut h, &mut c, 2, &server).await;
    h.request(3, "session/list", json!({})).await;
    let _ = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;

    h.request(
        4,
        "session/prompt",
        json!({"sessionId": "session", "prompt": [{"type": "text", "text": "first"}]}),
    )
    .await;
    let first_submit = c.call("session.submit").await;
    h.request(
        5,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [{"type": "text", "text": "FALLBACK_ONLY"}],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "Never sent"}}
        }),
    )
    .await;
    send(
        &mut h.writer,
        json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": 5}}),
    )
    .await;
    let cancelled = h.answer(5).await;
    assert_eq!(cancelled["error"]["code"], -32800, "{cancelled}");

    let ev = input(&first_submit, "u1", 2);
    c.ok(&first_submit, inserted(&first_submit, ev.clone()));
    c.event("main", ev);
    c.event("main", terminal("u1", 3, "applied"));
    c.event("main", turn("t1", 4, None));
    assert_eq!(h.answer(4).await["result"]["messageId"], "u1");

    h.request(
        6,
        "session/prompt",
        json!({
            "sessionId": "session",
            "idempotencyKey": "goal-k1",
            "prompt": [{"type": "text", "text": "FALLBACK_ONLY"}],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "While busy"}}
        }),
    )
    .await;
    let lookup = c.call("session.input_lookup").await;
    c.ok(&lookup, json!({"status": "unknown"}));
    let first_goal = h.answer(6).await;
    let mid = first_goal["result"]["messageId"]
        .as_str()
        .unwrap()
        .to_owned();
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 5,
        "goal": {"objective": "While busy", "status": {"kind": "active"}, "evaluator": false}
    })));
    let set_call = c.call("session.goal.set").await;
    assert_eq!(set_call["params"]["objective"], "While busy");
    c.ok(&set_call, json!({"sequence": 5}));
    let read_call = c.call("session.goal.get").await;
    assert!(server.answer_call(&c, &read_call));

    h.request(
        7,
        "session/prompt",
        json!({
            "sessionId": "session",
            "idempotencyKey": "goal-k1",
            "prompt": [{"type": "text", "text": "FALLBACK_ONLY"}],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "While busy"}}
        }),
    )
    .await;
    let dup = h.answer(7).await;
    assert_eq!(dup["result"]["messageId"], mid, "{dup}");

    h.request(
        8,
        "_lody/session/goal",
        json!({"sessionId": "session", "action": "pause"}),
    )
    .await;
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 6,
        "goal": {"objective": "While busy", "status": {"kind": "paused", "reason": "user"}, "evaluator": false}
    })));
    let pause_call = c.call("session.goal.pause").await;
    c.ok(&pause_call, json!({"sequence": 6}));
    let (pause_reply, frames) = drive_until_reply(&mut h, &mut c, 8, &server, |_, _| false).await;
    assert_eq!(pause_reply["result"]["goal"]["status"], "paused");
    assert!(
        !frames.iter().any(|f| {
            f["params"]["update"]["sessionUpdate"] == "state_update"
                && f["params"]["update"]["state"] == "idle"
        }),
        "busy turn must stay running: {frames:?}"
    );

    c.event("main", turn("t1", 7, Some("done")));
    loop {
        let frame = h.frame().await;
        let update = &frame["params"]["update"];
        if update["sessionUpdate"] == "state_update" && update["state"] == "idle" {
            assert_eq!(update["stopReason"], "end_turn");
            break;
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn v2_undeclared_client_ignores_goal_control_meta_and_rejects_goal_method() {
    let server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(None, false, &server).await;
    open_new_ext(&mut h, &mut c, 2, &server).await;
    h.request(
        3,
        "_lody/session/goal",
        json!({"sessionId": "session", "action": "clear"}),
    )
    .await;
    assert_eq!(h.answer(3).await["error"]["code"], -32601);

    h.request(
        4,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [{"type": "text", "text": "plain text"}],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "Ignored"}}
        }),
    )
    .await;
    let submit = loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        if call["method"] == "session.submit" {
            break call;
        }
        assert!(server.answer_call(&c, &call), "unexpected call: {call}");
    };
    assert_eq!(submit["params"]["user"]["content"][0]["text"], "plain text");
    let ev = input(&submit, "u1", 2);
    c.ok(&submit, inserted(&submit, ev.clone()));
    c.event("main", ev);
    c.event("main", terminal("u1", 3, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "u1");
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
    let mut branched = false;
    let snapshot = loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        match call["method"].as_str().unwrap_or_default() {
            "session.attach" => c.ok(&call, json!({"sequence": 3})),
            "session.branches" => {
                c.ok(&call, single_branch_directory(3));
                branched = true;
            }
            "session.goal.get" if branched => break call,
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

#[tokio::test]
async fn v2_fork_catchup_delivers_final_goal_title_and_usage_without_duplicates() {
    let cwd = std::fs::canonicalize("/tmp").unwrap();

    let mut server = ExtServer {
        goal: Some(Ok(json!({
            "branchId": "main",
            "through": 4,
            "goal": {"objective": "Untouched goal", "status": {"kind": "active"}, "evaluator": false}
        }))),
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(
        Some(json!({
            "ai.lody/goal": {"version": 1},
            "ai.lody/session_title": {"version": 1},
        })),
        false,
        &server,
    )
    .await;

    h.request(2, "session/fork", json!({"sessionId": "src", "cwd": cwd}))
        .await;
    let (forked, before_reply) = drive_until_reply(&mut h, &mut c, 2, &server, |c, call| {
        assert_ne!(
            call["method"], "session.goal.get",
            "fork must not block on pre-catchup goal read: {call}"
        );
        match call["method"].as_str().unwrap_or_default() {
            "session.summaries" | "session.list" => {
                c.ok(&call, json!([{"sessionId": "src", "cwd": cwd}]));
                true
            }
            "session.turn.get" => {
                c.ok(
                    &call,
                    json!({"branchId": "main", "through": 4, "turn": null}),
                );
                true
            }
            "session.fork" => {
                c.ok(&call, json!({"sessionId": "fork-untouched"}));
                true
            }
            "session.attach" => {
                c.ok(
                    &call,
                    json!({
                        "sequence": 4,
                        "title": "Copied Title",
                        "titleRevision": 1,
                        "titleSource": "manual",
                        "model": {"providerId": "p1", "modelId": "shared"}
                    }),
                );
                true
            }
            "session.branches" => {
                c.ok(&call, single_branch_directory(4));
                true
            }
            _ => false,
        }
    })
    .await;
    assert_eq!(forked["result"]["sessionId"], "fork-untouched", "{forked}");
    assert!(before_reply.is_empty(), "{before_reply:?}");

    let mut seen = Vec::new();
    let mut saw_goal = false;
    let mut saw_title = false;
    let mut saw_usage = false;
    while !saw_goal || !saw_title || !saw_usage {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.attach" => c.ok(
                        &call,
                        json!({
                            "sequence": 4,
                            "title": "Copied Title",
                            "titleRevision": 1,
                            "titleSource": "manual",
                            "model": {"providerId": "p1", "modelId": "shared"}
                        }),
                    ),
                    "session.branches" => c.ok(&call, single_branch_directory(4)),
                    "session.history" => c.ok(&call, page(4, json!([]))),
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                let u = &frame["params"]["update"];
                if u["sessionUpdate"] == "session_info_update"
                    && u["_meta"].get("ai.lody/goal").is_some()
                {
                    saw_goal = true;
                }
                if u["sessionUpdate"] == "session_info_update" && u.get("title").is_some() {
                    saw_title = true;
                }
                if u["sessionUpdate"] == "usage_update" {
                    saw_usage = true;
                }
                seen.push(frame);
            }
        }
    }
    h.request(3, "session/list", json!({})).await;
    let (list, trailing) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    seen.extend(trailing);

    let goals: Vec<_> = seen
        .iter()
        .filter(|f| {
            f["params"]["sessionId"] == "fork-untouched"
                && f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        })
        .collect();
    assert_eq!(goals.len(), 1, "{seen:?}");
    assert_eq!(
        goals[0]["params"]["update"]["_meta"]["ai.lody/goal"]["objective"],
        "Untouched goal"
    );
    let titles: Vec<_> = seen
        .iter()
        .filter(|f| {
            f["params"]["sessionId"] == "fork-untouched"
                && f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"].get("title").is_some()
        })
        .collect();
    assert_eq!(titles.len(), 1, "{seen:?}");
    assert_eq!(titles[0]["params"]["update"]["title"], "Copied Title");
    assert_eq!(
        titles[0]["params"]["update"]["_meta"]["ai.lody/title_source"],
        "explicit"
    );
    let usages: Vec<_> = seen
        .iter()
        .filter(|f| {
            f["params"]["sessionId"] == "fork-untouched"
                && f["params"]["update"]["sessionUpdate"] == "usage_update"
        })
        .collect();
    assert_eq!(usages.len(), 1, "{seen:?}");
    assert!(
        !seen.iter().any(|f| {
            f["params"]["update"]["sessionUpdate"] == "config_option_update"
                || f["method"] == "_lody/rate_limits/update"
        }),
        "untouched fork must not emit extra config or rate-limit updates: {seen:?}"
    );

    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 5,
        "goal": {"objective": "Updated during fork", "status": {"kind": "active"}, "evaluator": false}
    })));
    h.request(4, "session/fork", json!({"sessionId": "src", "cwd": cwd}))
        .await;
    let (forked_changed, before_changed) =
        drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
            assert_ne!(
                call["method"], "session.goal.get",
                "fork must not read stale pre-catchup goal: {call}"
            );
            match call["method"].as_str().unwrap_or_default() {
                "session.summaries" | "session.list" => {
                    c.ok(&call, json!([{"sessionId": "src", "cwd": cwd}]));
                    true
                }
                "session.turn.get" => {
                    c.ok(
                        &call,
                        json!({"branchId": "main", "through": 4, "turn": null}),
                    );
                    true
                }
                "session.fork" => {
                    c.ok(&call, json!({"sessionId": "fork-changed"}));
                    true
                }
                "session.attach" => {
                    c.ok(
                        &call,
                        json!({
                            "sequence": 4,
                            "title": "Stale Title",
                            "titleRevision": 1,
                            "titleSource": "manual",
                            "model": {"providerId": "p1", "modelId": "shared"}
                        }),
                    );
                    true
                }
                "session.branches" => {
                    c.ok(&call, single_branch_directory(4));
                    true
                }
                _ => false,
            }
        })
        .await;
    assert_eq!(
        forked_changed["result"]["sessionId"], "fork-changed",
        "{forked_changed}"
    );
    assert!(before_changed.is_empty(), "{before_changed:?}");

    let mut changed_seen = Vec::new();
    let mut saw_goal = false;
    let mut saw_title = false;
    let mut saw_usage = false;
    while !saw_goal || !saw_title || !saw_usage {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.attach" => c.ok(
                        &call,
                        json!({
                            "sequence": 5,
                            "title": "Fresh Title",
                            "titleRevision": 2,
                            "titleSource": "auto",
                            "model": {"providerId": "p1", "modelId": "shared"}
                        }),
                    ),
                    "session.branches" => c.ok(&call, single_branch_directory(5)),
                    "session.history" => c.ok(
                        &call,
                        page(
                            5,
                            json!([goal_input(
                                5,
                                "<dim-goal kind=\"state\" status=\"active\">Updated during fork</dim-goal>"
                            )]),
                        ),
                    ),
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                let u = &frame["params"]["update"];
                if u["sessionUpdate"] == "session_info_update"
                    && u["_meta"].get("ai.lody/goal").is_some()
                {
                    saw_goal = true;
                }
                if u["sessionUpdate"] == "session_info_update" && u.get("title").is_some() {
                    saw_title = true;
                }
                if u["sessionUpdate"] == "usage_update" {
                    saw_usage = true;
                }
                changed_seen.push(frame);
            }
        }
    }
    h.request(5, "session/list", json!({})).await;
    let (list, trailing) = drive_until_reply(&mut h, &mut c, 5, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    changed_seen.extend(trailing);

    let goals: Vec<_> = changed_seen
        .iter()
        .filter(|f| {
            f["params"]["sessionId"] == "fork-changed"
                && f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        })
        .collect();
    assert_eq!(goals.len(), 1, "{changed_seen:?}");
    assert_eq!(
        goals[0]["params"]["update"]["_meta"]["ai.lody/goal"]["objective"],
        "Updated during fork"
    );
    let titles: Vec<_> = changed_seen
        .iter()
        .filter(|f| {
            f["params"]["sessionId"] == "fork-changed"
                && f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"].get("title").is_some()
        })
        .collect();
    assert_eq!(titles.len(), 1, "{changed_seen:?}");
    assert_eq!(titles[0]["params"]["update"]["title"], "Fresh Title");
    assert_eq!(
        titles[0]["params"]["update"]["_meta"]["ai.lody/title_source"],
        "generated"
    );
    let usages: Vec<_> = changed_seen
        .iter()
        .filter(|f| {
            f["params"]["sessionId"] == "fork-changed"
                && f["params"]["update"]["sessionUpdate"] == "usage_update"
        })
        .collect();
    assert_eq!(usages.len(), 1, "{changed_seen:?}");
    assert!(
        !changed_seen
            .iter()
            .any(|f| f["params"]["update"]["sessionUpdate"] == "config_option_update"),
        "{changed_seen:?}"
    );

    let mut held_goal = None;
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 5,
        "goal": {
            "objective": "Recovered after timeout",
            "status": {"kind": "active"},
            "evaluator": false
        }
    })));
    h.request(6, "session/fork", json!({"sessionId": "src", "cwd": cwd}))
        .await;
    let (forked_stalled, before_stalled) =
        drive_until_reply(&mut h, &mut c, 6, &server, |c, call| {
            assert_ne!(call["method"], "session.goal.get", "{call}");
            match call["method"].as_str().unwrap_or_default() {
                "session.summaries" | "session.list" => {
                    c.ok(&call, json!([{"sessionId": "src", "cwd": cwd}]));
                    true
                }
                "session.turn.get" => {
                    c.ok(
                        &call,
                        json!({"branchId": "main", "through": 4, "turn": null}),
                    );
                    true
                }
                "session.fork" => {
                    c.ok(&call, json!({"sessionId": "fork-stalled"}));
                    true
                }
                "session.attach" => {
                    c.ok(
                        &call,
                        json!({
                            "sequence": 4,
                            "title": "Stalled Goal Title",
                            "titleRevision": 1,
                            "titleSource": "manual",
                            "model": {"providerId": "p1", "modelId": "shared"}
                        }),
                    );
                    true
                }
                "session.branches" => {
                    c.ok(&call, single_branch_directory(4));
                    true
                }
                _ => false,
            }
        })
        .await;
    assert_eq!(forked_stalled["result"]["sessionId"], "fork-stalled");
    assert!(before_stalled.is_empty(), "{before_stalled:?}");

    let mut saw_title = false;
    let mut saw_usage = false;
    while held_goal.is_none() || !saw_title || !saw_usage {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.attach" => c.ok(
                        &call,
                        json!({
                            "sequence": 4,
                            "title": "Stalled Goal Title",
                            "titleRevision": 1,
                            "titleSource": "manual",
                            "model": {"providerId": "p1", "modelId": "shared"}
                        }),
                    ),
                    "session.branches" => c.ok(&call, single_branch_directory(4)),
                    "session.history" => c.ok(&call, page(4, json!([]))),
                    "session.goal.get" if held_goal.is_none() => held_goal = Some(call),
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                let u = &frame["params"]["update"];
                if frame["params"]["sessionId"] == "fork-stalled" {
                    assert!(
                        u["_meta"].get("ai.lody/goal").is_none(),
                        "stalled goal read must not emit before refresh: {frame}"
                    );
                    if u["sessionUpdate"] == "session_info_update" && u.get("title").is_some() {
                        saw_title = true;
                    }
                    if u["sessionUpdate"] == "usage_update" {
                        saw_usage = true;
                    }
                }
            }
        }
    }
    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "session.event",
            "params": {
                "sessionId": "fork-stalled",
                "branchId": "main",
                "event": goal_input(
                    5,
                    "<dim-goal kind=\"state\" status=\"active\">Recovered after timeout</dim-goal>"
                )
            }
        }))
        .unwrap();
    let (refreshed, _) = tokio::time::timeout(
        Duration::from_secs(30),
        drive_until_frame(&mut h, &mut c, &server, |f| {
            f["params"]["sessionId"] == "fork-stalled"
                && f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"]["ai.lody/goal"]["objective"]
                    == "Recovered after timeout"
        }),
    )
    .await
    .expect("forked session must refresh goal after stalled first read times out");
    assert_eq!(refreshed["params"]["sessionId"], "fork-stalled");
    drop(held_goal);
    h.finish().await;

    let server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(None, false, &server).await;
    h.request(2, "session/fork", json!({"sessionId": "src", "cwd": cwd}))
        .await;
    let (forked_plain, before_plain) = drive_until_reply(&mut h, &mut c, 2, &server, |c, call| {
        assert_ne!(call["method"], "session.goal.get", "{call}");
        match call["method"].as_str().unwrap_or_default() {
            "session.summaries" | "session.list" => {
                c.ok(&call, json!([{"sessionId": "src", "cwd": cwd}]));
                true
            }
            "session.turn.get" => {
                c.ok(
                    &call,
                    json!({"branchId": "main", "through": 4, "turn": null}),
                );
                true
            }
            "session.fork" => {
                c.ok(&call, json!({"sessionId": "fork-plain"}));
                true
            }
            "session.attach" => {
                c.ok(
                    &call,
                    json!({
                        "sequence": 4,
                        "title": "Plain Title",
                        "titleRevision": 1,
                        "titleSource": "manual",
                        "model": {"providerId": "p1", "modelId": "shared"}
                    }),
                );
                true
            }
            "session.branches" => {
                c.ok(&call, single_branch_directory(4));
                true
            }
            _ => false,
        }
    })
    .await;
    assert_eq!(forked_plain["result"]["sessionId"], "fork-plain");
    assert!(before_plain.is_empty(), "{before_plain:?}");

    let mut plain_seen = Vec::new();
    let mut saw_title = false;
    let mut saw_usage = false;
    while !saw_title || !saw_usage {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                assert_ne!(call["method"], "session.goal.get", "{call}");
                match call["method"].as_str().unwrap_or_default() {
                    "session.attach" => c.ok(
                        &call,
                        json!({
                            "sequence": 4,
                            "title": "Plain Title",
                            "titleRevision": 1,
                            "titleSource": "manual",
                            "model": {"providerId": "p1", "modelId": "shared"}
                        }),
                    ),
                    "session.branches" => c.ok(&call, single_branch_directory(4)),
                    "session.history" => c.ok(&call, page(4, json!([]))),
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                let u = &frame["params"]["update"];
                if u["sessionUpdate"] == "session_info_update" && u.get("title").is_some() {
                    saw_title = true;
                }
                if u["sessionUpdate"] == "usage_update" {
                    saw_usage = true;
                }
                plain_seen.push(frame);
            }
        }
    }
    h.request(3, "session/list", json!({})).await;
    let (list, trailing) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        assert_ne!(call["method"], "session.goal.get", "{call}");
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    plain_seen.extend(trailing);

    let titles: Vec<_> = plain_seen
        .iter()
        .filter(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"].get("title").is_some()
        })
        .collect();
    assert_eq!(titles.len(), 1, "{plain_seen:?}");
    assert_eq!(titles[0]["params"]["update"]["title"], "Plain Title");
    assert!(titles[0]["params"]["update"].get("_meta").is_none());
    let usages: Vec<_> = plain_seen
        .iter()
        .filter(|f| f["params"]["update"]["sessionUpdate"] == "usage_update")
        .collect();
    assert_eq!(usages.len(), 1, "{plain_seen:?}");
    assert!(
        !plain_seen.iter().any(|f| {
            f["params"]["update"]["sessionUpdate"] == "config_option_update"
                || f["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
        }),
        "{plain_seen:?}"
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_in_flight_goal_control_handles_branch_switch_disconnect_and_close() {
    let (mut h, mut c, mut server) = open_declared_ext().await;

    h.request(
        3,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [{"type": "text", "text": "placeholder"}],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "Old main goal"}}
        }),
    )
    .await;
    let mut held_set = None;
    let (accepted, _) = drive_until_reply(&mut h, &mut c, 3, &server, |_, call| {
        if call["method"] == "session.goal.set" {
            held_set = Some(call);
            return true;
        }
        false
    })
    .await;
    assert!(accepted["result"]["messageId"].is_string(), "{accepted}");
    let held_set = match held_set {
        Some(call) => call,
        None => loop {
            let call = timeout_at(c.deadline, c.native.recv())
                .await
                .unwrap()
                .unwrap();
            if call["method"] == "session.goal.set" {
                break call;
            }
            assert!(server.answer_call(&c, &call), "unexpected call: {call}");
        },
    };
    assert_eq!(held_set["params"]["branchId"], "main");

    server.goal = Some(Ok(json!({
        "branchId": "child",
        "through": 2,
        "goal": {"objective": "Child goal", "status": {"kind": "active"}, "evaluator": false}
    })));
    c.event("main", changed("child", 1));
    let child_goal = loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.turn.get" => c.ok(&call, json!({"branchId": "child", "through": 2, "turn": null})),
                    "session.history" => c.ok(&call, page(2, json!([]))),
                    "session.branches" => c.ok(&call, json!({
                        "defaultBranchId": "child",
                        "branches": [{"branchId": "child", "head": 2, "state": "open"}]
                    })),
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                if frame["params"]["update"]["sessionUpdate"] == "session_info_update"
                    && frame["params"]["update"]["_meta"].get("ai.lody/goal").is_some()
                {
                    break frame;
                }
            }
        }
    };
    assert_eq!(
        child_goal["params"]["update"]["_meta"]["ai.lody/goal"],
        json!({"objective": "Child goal", "status": "active"})
    );

    c.ok(&held_set, json!({"sequence": 5}));
    let (idle, after_set) = {
        let mut seen = Vec::new();
        loop {
            tokio::select! {
                call = timeout_at(c.deadline, c.native.recv()) => {
                    let call = call.unwrap().unwrap();
                    if call["method"] == "session.goal.get" && call["params"]["branchId"] == "main" {
                        c.ok(&call, json!({
                            "branchId": "main",
                            "through": 5,
                            "goal": {"objective": "Old main goal", "status": {"kind": "active"}, "evaluator": false}
                        }));
                    } else {
                        assert!(server.answer_call(&c, &call), "unexpected call: {call}");
                    }
                }
                frame = h.frame() => {
                    if frame["params"]["update"]["sessionUpdate"] == "state_update"
                        && frame["params"]["update"]["state"] == "idle"
                    {
                        break (frame, seen);
                    }
                    seen.push(frame);
                }
            }
        }
    };
    assert_eq!(idle["params"]["update"]["stopReason"], "end_turn");
    h.request(4, "session/list", json!({})).await;
    let (list, trailing) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    for frame in after_set.into_iter().chain(trailing) {
        assert_ne!(
            frame["params"]["update"]["_meta"]["ai.lody/goal"]["objective"], "Old main goal",
            "stale goal from old branch leaked onto child branch: {frame}"
        );
    }

    h.request(
        98,
        "_lody/session/goal",
        json!({"sessionId":"session","action":"pause"}),
    )
    .await;
    h.changed(98).await;
    reload_ext(&mut h, &mut c, &server, "child", 2).await;
    h.request(
        5,
        "_lody/session/goal",
        json!({"sessionId": "session", "action": "pause"}),
    )
    .await;
    let held_pause = loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        if call["method"] == "session.goal.pause" {
            break call;
        }
        assert!(server.answer_call(&c, &call), "unexpected call: {call}");
    };
    assert_eq!(held_pause["params"]["branchId"], "child");
    server.goal = Some(Ok(json!({"branchId": "main", "through": 6, "goal": null})));
    c.event("main", changed("main", 6));
    let main_goal = loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.turn.get" => c.ok(&call, json!({"branchId": "main", "through": 6, "turn": null})),
                    "session.history" => c.ok(&call, page(6, json!([]))),
                    "session.branches" => c.ok(&call, single_branch_directory(6)),
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                if frame["params"]["update"]["sessionUpdate"] == "session_info_update"
                    && frame["params"]["update"]["_meta"].get("ai.lody/goal") == Some(&Value::Null)
                {
                    break frame;
                }
            }
        }
    };
    assert_eq!(
        main_goal["params"]["update"]["_meta"].get("ai.lody/goal"),
        Some(&Value::Null)
    );
    c.ok(&held_pause, json!({"sequence": 3}));
    let (pause_reply, during_pause) = drive_until_reply(&mut h, &mut c, 5, &server, |c, call| {
        if call["method"] == "session.goal.get" && call["params"]["branchId"] == "child" {
            c.ok(&call, json!({
                "branchId": "child",
                "through": 3,
                "goal": {"objective": "Child goal", "status": {"kind": "paused", "reason": "user"}, "evaluator": false}
            }));
            return true;
        }
        false
    })
    .await;
    assert_eq!(pause_reply["result"]["goal"]["status"], "paused");
    for frame in during_pause {
        assert_ne!(
            frame["params"]["update"]["_meta"]["ai.lody/goal"]["objective"], "Child goal",
            "stale _lody/session/goal update leaked onto main branch: {frame}"
        );
    }

    h.request(
        98,
        "session/prompt",
        json!({"sessionId":"session","prompt":[],
        "_meta":{"ai.lody/goal_control":{"version":1,"action":"clear"}}}),
    )
    .await;
    h.changed(98).await;
    reload_ext(&mut h, &mut c, &server, "main", 6).await;
    h.request(
        6,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [{"type": "text", "text": "placeholder"}],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "Lost on disconnect"}}
        }),
    )
    .await;
    let mut held_disconnect = None;
    let (accepted_dc, _) = drive_until_reply(&mut h, &mut c, 6, &server, |_, call| {
        if call["method"] == "session.goal.set" {
            held_disconnect = Some(call);
            return true;
        }
        false
    })
    .await;
    assert!(
        accepted_dc["result"]["messageId"].is_string(),
        "{accepted_dc}"
    );
    let _held_disconnect = match held_disconnect {
        Some(call) => call,
        None => loop {
            let call = timeout_at(c.deadline, c.native.recv())
                .await
                .unwrap()
                .unwrap();
            if call["method"] == "session.goal.set" {
                break call;
            }
            assert!(server.answer_call(&c, &call), "unexpected call: {call}");
        },
    };
    c.frames.send(json!("restarted-instance")).unwrap();
    let mut got_error_idle = false;
    let mut restored = false;
    while !got_error_idle || !restored {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.attach" => c.ok(&call, json!({"sequence": 6})),
                    "session.branches" => c.ok(&call, single_branch_directory(6)),
                    "session.history" => c.ok(&call, page(6, json!([]))),
                    "session.turn.get" => c.ok(&call, json!({"branchId": "main", "through": 6, "turn": null})),
                    "session.goal.get" => {
                        c.ok(&call, json!({"branchId": "main", "through": 6, "goal": null}));
                        restored = true;
                    }
                    _ => assert!(server.answer_call(&c, &call), "unexpected call: {call}"),
                }
            }
            frame = h.frame() => {
                assert_ne!(
                    frame["params"]["update"]["_meta"]["ai.lody/goal"]["objective"],
                    "Lost on disconnect",
                    "disconnected goal control leaked: {frame}"
                );
                if frame["params"]["update"]["sessionUpdate"] == "state_update"
                    && frame["params"]["update"]["state"] == "idle"
                    && frame["params"]["update"]["stopReason"] == "error"
                {
                    assert_eq!(
                        frame["params"]["update"]["error"]["message"],
                        "App Server disconnected"
                    );
                    got_error_idle = true;
                }
            }
        }
    }
    h.finish().await;

    let (mut h, mut c, server) = open_declared_ext().await;
    h.request(
        3,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [{"type": "text", "text": "placeholder"}],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "Closed mid-flight"}}
        }),
    )
    .await;
    let mut held_close = None;
    let (accepted_close, _) = drive_until_reply(&mut h, &mut c, 3, &server, |_, call| {
        if call["method"] == "session.goal.set" {
            held_close = Some(call);
            return true;
        }
        false
    })
    .await;
    assert!(
        accepted_close["result"]["messageId"].is_string(),
        "{accepted_close}"
    );
    let held_close = match held_close {
        Some(call) => call,
        None => loop {
            let call = timeout_at(c.deadline, c.native.recv())
                .await
                .unwrap()
                .unwrap();
            if call["method"] == "session.goal.set" {
                break call;
            }
            assert!(server.answer_call(&c, &call), "unexpected call: {call}");
        },
    };

    h.request(4, "session/close", json!({"sessionId": "session"}))
        .await;
    c.ok(&held_close, json!({"sequence": 2}));
    let (closed, during_close) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.list" => {
                c.ok(
                    &call,
                    json!([{"sessionId": "session", "cwd": "/tmp", "attachedClients": 1}]),
                );
                true
            }
            "session.branches" => {
                c.ok(&call, single_branch_directory(2));
                true
            }
            "session.turn.get" => {
                c.ok(&call, json!({"branchId": "main", "through": 2, "turn": null}));
                true
            }
            "session.stop" | "session.idle" => {
                c.ok(&call, json!({}));
                true
            }
            "session.goal.pause" => {
                c.ok(&call, json!({"sequence": 2}));
                true
            }
            "session.goal.get" => {
                c.ok(&call, json!({
                    "branchId": "main",
                    "through": 2,
                    "goal": {"objective": "Closed mid-flight", "status": {"kind": "active"}, "evaluator": false}
                }));
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(closed["result"].is_object(), "{closed}");
    let cancelled_idles: Vec<_> = during_close
        .iter()
        .filter(|f| {
            f["params"]["update"]["sessionUpdate"] == "state_update"
                && f["params"]["update"]["state"] == "idle"
                && f["params"]["update"]["stopReason"] == "cancelled"
        })
        .collect();
    assert_eq!(cancelled_idles.len(), 1, "{during_close:?}");
    for frame in &during_close {
        assert!(
            !(frame["params"]["update"]["sessionUpdate"] == "session_info_update"
                && frame["params"]["update"]["_meta"]
                    .get("ai.lody/goal")
                    .is_some()),
            "goal update must not leak during session/close: {frame}"
        );
    }
    h.finish().await;
}

#[tokio::test]
async fn v2_queued_goal_control_cancels_when_branch_changes_before_dispatch() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    h.request(
        3,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "main work"}}
        }),
    )
    .await;
    assert!(h.answer(3).await["result"]["messageId"].is_string());
    let held = c.call("session.goal.set").await;
    assert_eq!(held["params"]["branchId"], "main");

    h.request(
        4,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "clear"}}
        }),
    )
    .await;
    assert!(h.answer(4).await["result"]["messageId"].is_string());

    server.goal = Some(Ok(json!({
        "branchId": "child",
        "through": 2,
        "goal": {"objective": "unrelated child", "status": {"kind": "active"}, "evaluator": false}
    })));
    c.event("main", changed("child", 1));
    loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.turn.get" => c.ok(&call, json!({"branchId": "child", "through": 2, "turn": null})),
                    "session.history" => c.ok(&call, page(2, json!([]))),
                    "session.branches" => c.ok(&call, json!({
                        "defaultBranchId": "child",
                        "branches": [{"branchId": "child", "head": 2, "state": "open"}]
                    })),
                    _ => assert!(server.answer_call(&c, &call), "{call}"),
                }
            }
            frame = h.frame() => {
                if frame["params"]["update"]["_meta"]["ai.lody/goal"]["objective"] == "unrelated child" {
                    break;
                }
            }
        }
    }

    c.ok(&held, json!({"sequence": 3}));
    let idle = loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                assert_ne!(
                    call["method"], "session.goal.clear",
                    "queued clear from main must not run after branch switch: {call}"
                );
                if call["method"] == "session.goal.get" && call["params"]["branchId"] == "main" {
                    c.ok(&call, json!({
                        "branchId": "main",
                        "through": 3,
                        "goal": {"objective": "main work", "status": {"kind": "active"}, "evaluator": false}
                    }));
                } else {
                    assert!(server.answer_call(&c, &call), "{call}");
                }
            }
            frame = h.frame() => {
                if frame["params"]["update"]["sessionUpdate"] == "state_update"
                    && frame["params"]["update"]["state"] == "idle"
                {
                    break frame;
                }
            }
        }
    };
    assert_eq!(
        idle["params"]["update"]["stopReason"], "cancelled",
        "{idle}"
    );

    h.request(5, "session/list", json!({})).await;
    let (list, trailing) = drive_until_reply(&mut h, &mut c, 5, &server, |c, call| {
        assert_ne!(
            call["method"], "session.goal.clear",
            "clear must not be dispatched after cancellation: {call}"
        );
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    for frame in trailing {
        assert!(
            !(frame["params"]["update"]["sessionUpdate"] == "session_info_update"
                && frame["params"]["update"]["_meta"]
                    .get("ai.lody/goal")
                    .is_some()),
            "child branch goal must stay intact: {frame}"
        );
    }
    h.finish().await;
}

#[tokio::test]
async fn v2_held_resume_content_preserves_turn_id_at_consumption_across_turns() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    let held = start_live_resume_to_goal(&mut h, &mut c, 0).await;
    c.event(
        "main",
        json!({
            "id": "u",
            "sequence": 1,
            "create_at": 1,
            "type": "input",
            "name": "message",
            "data": {"user": {"content": [{"type": "text", "text": "first"}]}}
        }),
    );
    c.event("main", terminal("u", 2, "applied"));
    c.event("main", turn("A", 3, None));
    c.event("main", consumed_event(4, "u"));
    c.event("main", model_start_event("A", 5));
    c.event(
        "main",
        json!({
            "id": "out",
            "sequence": 6,
            "create_at": 1,
            "type": "step",
            "name": "text",
            "data": {"turn_id": "A", "request_id": "r5", "delta": "answer"}
        }),
    );
    c.event(
        "main",
        json!({
            "id": "end",
            "sequence": 7,
            "create_at": 1,
            "type": "step",
            "name": "model-output-end",
            "data": {"turn_id": "A", "request_id": "r5", "status": "completed", "finish_reason": "end_turn"}
        }),
    );
    c.event("main", turn("A", 8, Some("done")));
    c.event(
        "main",
        json!({
            "id": "v",
            "sequence": 9,
            "create_at": 1,
            "type": "input",
            "name": "message",
            "data": {"user": {"content": [{"type": "text", "text": "second"}]}}
        }),
    );
    c.event("main", terminal("v", 10, "applied"));
    c.event("main", turn("B", 11, None));
    c.event("main", consumed_event(12, "v"));

    server.goal = Some(Ok(json!({"branchId": "main", "through": 12, "goal": null})));
    assert!(server.answer_call(&c, &held));
    let (reply, frames) = drive_until_reply(&mut h, &mut c, 3, &server, |_, _| false).await;
    assert!(reply["result"].is_object(), "{reply}");

    let u_frames: Vec<_> = frames
        .iter()
        .map(|f| &f["params"]["update"])
        .filter(|u| u["sessionUpdate"] == "user_message" && u["messageId"] == "u")
        .collect();
    assert_eq!(u_frames.len(), 2, "{u_frames:?}");
    assert!(u_frames[0].get("_meta").is_none(), "{u_frames:?}");
    assert_eq!(u_frames[0]["content"][0]["text"], "first");
    assert!(u_frames[1].get("content").is_none(), "{u_frames:?}");
    assert_eq!(
        u_frames[1]["_meta"],
        json!({"ai.lody/turn_id": "A", "lody": {"turnId": "A"}})
    );

    let answer = frames
        .iter()
        .map(|f| &f["params"]["update"])
        .find(|u| u["sessionUpdate"] == "agent_message_chunk" && u["messageId"] == "r5")
        .expect("answer chunk emitted");
    assert_eq!(
        answer["_meta"],
        json!({"ai.lody/turn_id": "A", "lody": {"turnId": "A"}})
    );

    let v_frames: Vec<_> = frames
        .iter()
        .map(|f| &f["params"]["update"])
        .filter(|u| u["sessionUpdate"] == "user_message" && u["messageId"] == "v")
        .collect();
    assert_eq!(v_frames.len(), 2, "{v_frames:?}");
    assert!(v_frames[0].get("_meta").is_none(), "{v_frames:?}");
    assert!(v_frames[1].get("content").is_none(), "{v_frames:?}");
    assert_eq!(
        v_frames[1]["_meta"],
        json!({"ai.lody/turn_id": "B", "lody": {"turnId": "B"}})
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_stalled_goal_control_post_write_read_times_out_and_unblocks_queue() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    h.request(
        3,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "pause"}}
        }),
    )
    .await;
    assert!(h.answer(3).await["result"]["messageId"].is_string());
    c.answer("session.goal.pause", json!({"sequence": 1})).await;
    let held_read = c.call("session.goal.get").await;

    h.cancel().await;
    h.request(
        4,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "clear"}}
        }),
    )
    .await;
    assert!(h.answer(4).await["result"]["messageId"].is_string());

    server.goal = Some(Ok(json!({"branchId": "main", "through": 2, "goal": null})));
    let clear_call = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let call = c.native.recv().await.unwrap();
            if call["method"] == "session.goal.clear" {
                break call;
            }
            assert!(server.answer_call(&c, &call), "unexpected call: {call}");
        }
    })
    .await
    .expect("queued clear must dispatch after optional post-write goal read times out");
    assert_eq!(clear_call["params"]["branchId"], "main");
    c.ok(&clear_call, json!({"sequence": 2}));
    let (idle, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "state_update"
            && f["params"]["update"]["state"] == "idle"
    })
    .await;
    assert_eq!(
        idle["params"]["update"]["stopReason"], "cancelled",
        "{idle}"
    );
    drop(held_read);
    h.finish().await;
}

#[tokio::test]
async fn v2_branch_switch_clears_displayed_goal_even_if_refresh_fails_and_skips_undeclared() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 1,
        "goal": {"objective": "only main", "status": {"kind": "active"}, "evaluator": false}
    })));
    c.event(
        "main",
        goal_input(
            1,
            "<dim-goal kind=\"state\" status=\"active\">only main</dim-goal>",
        ),
    );
    let _ = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["_meta"]["ai.lody/goal"]["objective"] == "only main"
    })
    .await;

    h.request(
        3,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "pause"}}
        }),
    )
    .await;
    assert!(h.answer(3).await["result"]["messageId"].is_string());
    let held = c.call("session.goal.pause").await;

    c.event("main", changed("child", 2));
    let mut failed = false;
    let mut updates = Vec::new();
    while !failed {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.turn.get" => c.ok(&call, json!({"branchId": "child", "through": 2, "turn": null})),
                    "session.history" => c.ok(&call, page(2, json!([]))),
                    "session.branches" => c.ok(&call, json!({
                        "defaultBranchId": "child",
                        "branches": [{"branchId": "child", "head": 2, "state": "open"}]
                    })),
                    "session.goal.get" => {
                        assert_eq!(call["params"]["branchId"], "child");
                        c.reject(&call, "temporarily_unavailable");
                        failed = true;
                    }
                    _ => assert!(server.answer_call(&c, &call), "{call}"),
                }
            }
            frame = h.frame() => updates.push(frame),
        }
    }

    c.ok(&held, json!({"sequence": 3}));
    loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                if call["method"] == "session.goal.get" && call["params"]["branchId"] == "main" {
                    c.ok(&call, json!({
                        "branchId": "main",
                        "through": 3,
                        "goal": {"objective": "only main", "status": {"kind": "paused", "reason": "user"}, "evaluator": false}
                    }));
                } else {
                    assert!(server.answer_call(&c, &call), "{call}");
                }
            }
            frame = h.frame() => {
                let idle = frame["params"]["update"]["state"] == "idle";
                updates.push(frame);
                if idle {
                    break;
                }
            }
        }
    }
    h.request(4, "session/list", json!({})).await;
    let (_, trailing) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    updates.extend(trailing);
    let clears: Vec<_> = updates
        .iter()
        .filter(|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["_meta"].get("ai.lody/goal") == Some(&Value::Null)
        })
        .collect();
    assert_eq!(
        clears.len(),
        1,
        "expected single clear on branch switch: {updates:?}"
    );
    for frame in &updates {
        assert_ne!(
            frame["params"]["update"]["_meta"]["ai.lody/goal"]["objective"], "only main",
            "old branch goal must not re-appear: {frame}"
        );
    }
    h.finish().await;

    let server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(None, false, &server).await;
    open_new_ext(&mut h, &mut c, 2, &server).await;
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    c.event("main", changed("child", 2));
    let mut plain_updates = Vec::new();
    let mut switched_usage = false;
    while !switched_usage {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                assert_ne!(call["method"], "session.goal.get", "undeclared client must not read goal: {call}");
                match call["method"].as_str().unwrap_or_default() {
                    "session.turn.get" => c.ok(&call, json!({"branchId": "child", "through": 2, "turn": null})),
                    "session.history" => c.ok(&call, page(2, json!([]))),
                    "session.branches" => c.ok(&call, json!({
                        "defaultBranchId": "child",
                        "branches": [{"branchId": "child", "head": 2, "state": "open"}]
                    })),
                    _ => assert!(server.answer_call(&c, &call), "{call}"),
                }
            }
            frame = h.frame() => {
                if frame["params"]["update"]["sessionUpdate"] == "usage_update" {
                    switched_usage = true;
                }
                plain_updates.push(frame);
            }
        }
    }
    for frame in &plain_updates {
        assert_ne!(
            frame["params"]["update"]["sessionUpdate"], "session_info_update",
            "undeclared client must not receive goal clear on branch switch: {frame}"
        );
    }
    h.finish().await;
}

#[derive(Clone, Copy, Default)]
struct DeclaredFlags {
    session_title: bool,
    model_capabilities: bool,
    rate_limits: bool,
    goal: bool,
    fork_at_turn: bool,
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
    if expected.goal {
        expected_init.insert(
            "ai.lody/goal".into(),
            json!({
                "version": 1,
                "actions": ["set", "pause", "resume", "clear"],
                "controlActions": ["pause", "clear"],
                "promptActions": ["set", "pause", "resume", "clear"],
            }),
        );
    }
    if expected.session_title {
        expected_init.insert("ai.lody/session_title".into(), json!({"version": 1}));
    }
    if expected.usage {
        expected_init.insert("ai.lody/usage".into(), json!({"version": 1}));
    }
    if expected.fork_at_turn {
        expected_init.insert("ai.lody/fork_at_turn".into(), json!({"version": 1}));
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
            json!({"ai.lody/fork_at_turn": {"version": 1}}),
            DeclaredFlags {
                fork_at_turn: true,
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
                fork_at_turn: true,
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
                fork_at_turn: true,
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

#[tokio::test]
async fn fork_uses_root_with_side_branches_on_a_server_without_default_switching() {
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let server = ExtServer::default();
    for (turn, at) in [(None, 9), (Some("t"), 4)] {
        let (mut h, mut c, _) = init_ext(
            Some(json!({"ai.lody/fork_at_turn":{"version":1}})),
            false,
            &server,
        )
        .await;
        let mut params = json!({"sessionId":"src","cwd":cwd});
        if let Some(turn) = turn {
            params["_meta"] = json!({"ai.lody/fork_at_turn":{"version":1,"turnId":turn}});
        }
        h.request(2, "session/fork", params).await;
        let (reply, _) = drive_until_reply(&mut h, &mut c, 2, &server, |c, call| {
            let args = &call["params"];
            let result = match call["method"].as_str().unwrap() {
                "session.list" => json!([{"sessionId":"src","cwd":cwd}]),
                "session.branches" if args["sessionId"] == "src" => json!({"branches":[
                    {"branchId":"main","head":9,"state":"open"},
                    {"branchId":"side","head":2,"state":"open",
                     "parentBranchId":"main","branchPoint":4}
                ]}),
                "session.turn.get" => {
                    assert_eq!(args["branchId"], "main");
                    assert_eq!(args["turnId"].as_str(), turn);
                    json!({"branchId":"main","through":9,
                           "turn":{"turnId":"t","sequence":4,"ended":true}})
                }
                "session.fork" => {
                    assert_eq!(args, &json!({"sessionId":"src","at":at}));
                    json!({"sessionId":"copy","sequence":at})
                }
                "session.attach" => json!({"sequence":at,
                    "model":{"providerId":"p1","modelId":"shared"}}),
                "session.branches" => single_branch_directory(at),
                _ => return false,
            };
            c.ok(&call, result);
            true
        })
        .await;
        assert_eq!(reply["result"]["sessionId"], "copy", "{reply}");
        h.finish().await;
    }
}

#[tokio::test]
async fn v2_goal_and_fork_at_turn_declarations_isolate_each_other_and_other_keys() {
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let server = ExtServer::default();

    let (mut h, mut c, init) = init_ext(
        Some(json!({"ai.lody/goal": {"version": 1}})),
        false,
        &server,
    )
    .await;
    assert!(
        init["result"]["capabilities"]["_meta"]
            .get("ai.lody/goal")
            .is_some()
    );
    assert!(
        init["result"]["capabilities"]["_meta"]
            .get("ai.lody/fork_at_turn")
            .is_none(),
        "{init}"
    );
    open_new_ext(&mut h, &mut c, 2, &server).await;
    c.event("main", turn("t1", 1, None));
    c.event(
        "main",
        json!({
            "id": "tx1",
            "sequence": 2,
            "create_at": 1,
            "type": "step",
            "name": "text",
            "data": {"turn_id": "t1", "request_id": "r1", "delta": "hi"}
        }),
    );
    let (chunk, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
    })
    .await;
    assert!(
        chunk["params"]["update"].get("_meta").is_none(),
        "goal-only client must not receive turn_id metadata: {chunk}"
    );
    h.request(
        3,
        "session/fork",
        json!({
            "sessionId": "session",
            "cwd": cwd,
            "_meta": {"ai.lody/fork_at_turn": {"version": 1, "turnId": "t1"}}
        }),
    )
    .await;
    let (forked, _) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| match call["method"]
        .as_str()
        .unwrap_or_default()
    {
        "session.summaries" | "session.list" => {
            c.ok(&call, json!([{"sessionId": "session", "cwd": cwd}]));
            true
        }
        "session.turn.get" => {
            assert!(
                call["params"].get("turnId").is_none(),
                "goal-only client must ignore ai.lody/fork_at_turn: {call}"
            );
            c.ok(
                &call,
                json!({"branchId": "main", "through": 2, "turn": null}),
            );
            true
        }
        "session.fork" => {
            c.ok(&call, json!({"sessionId": "fork-no-turn"}));
            true
        }
        "session.attach" => {
            c.ok(
                &call,
                json!({"sequence": 2, "model": {"providerId": "p1", "modelId": "shared"}}),
            );
            true
        }
        "session.branches" => {
            c.ok(&call, single_branch_directory(2));
            true
        }
        _ => false,
    })
    .await;
    assert_eq!(forked["result"]["sessionId"], "fork-no-turn");
    h.finish().await;

    let (mut h, mut c, init) = init_ext(
        Some(json!({"ai.lody/fork_at_turn": {"version": 1}})),
        false,
        &server,
    )
    .await;
    assert!(
        init["result"]["capabilities"]["_meta"]
            .get("ai.lody/fork_at_turn")
            .is_some(),
        "{init}"
    );
    assert!(
        init["result"]["capabilities"]["_meta"]
            .get("ai.lody/goal")
            .is_none(),
        "{init}"
    );
    open_new_ext(&mut h, &mut c, 2, &server).await;
    h.request(
        3,
        "_lody/session/goal",
        json!({"sessionId": "session", "action": "clear"}),
    )
    .await;
    assert_eq!(h.answer(3).await["error"]["code"], -32601);
    h.request(
        4,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [{"type": "text", "text": "keep me"}],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "clear"}}
        }),
    )
    .await;
    let submit = loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(call["method"], "session.goal.clear", "{call}");
        if call["method"] == "session.submit" {
            break call;
        }
        assert!(server.answer_call(&c, &call), "{call}");
    };
    assert_eq!(submit["params"]["user"]["content"][0]["text"], "keep me");
    let ev = input(&submit, "u1", 1);
    c.ok(&submit, inserted(&submit, ev.clone()));
    c.event("main", ev);
    c.event("main", terminal("u1", 2, "applied"));
    c.event("main", turn("t1", 3, None));
    c.event("main", consumed_event(4, "u1"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "u1");
    let (patched, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "user_message"
            && f["params"]["update"]["messageId"] == "u1"
            && f["params"]["update"]["_meta"]
                .get("ai.lody/turn_id")
                .is_some()
    })
    .await;
    assert_eq!(
        patched["params"]["update"]["_meta"],
        json!({"ai.lody/turn_id": "t1", "lody": {"turnId": "t1"}})
    );
    h.finish().await;

    let (mut h, mut c, init) = init_ext(
        Some(json!({
            "ai.lody/fork_at_turn": null,
            "lody": {"forkAtTurn": {"version": 1}},
        })),
        false,
        &server,
    )
    .await;
    assert!(
        init["result"]["capabilities"]["_meta"]
            .get("ai.lody/fork_at_turn")
            .is_none(),
        "top-level null must override legacy lody.forkAtTurn: {init}"
    );
    open_new_ext(&mut h, &mut c, 2, &server).await;
    c.event("main", turn("t1", 1, None));
    c.event(
        "main",
        json!({
            "id": "tx1",
            "sequence": 2,
            "create_at": 1,
            "type": "step",
            "name": "text",
            "data": {"turn_id": "t1", "request_id": "r1", "delta": "hi"}
        }),
    );
    let (chunk, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
    })
    .await;
    assert!(
        chunk["params"]["update"].get("_meta").is_none(),
        "overridden fork_at_turn must omit turn_id metadata: {chunk}"
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_and_goal_control_reject_subagent_child_session_ids() {
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(
        Some(json!({
            "ai.lody/goal": {"version": 1},
            "ai.lody/fork_at_turn": {"version": 1},
        })),
        false,
        &server,
    )
    .await;
    open_new_ext(&mut h, &mut c, 2, &server).await;

    let child = json!(["subagent", "session", "member-1"]).to_string();
    c.event(
        "main",
        json!({
            "id": "req-child",
            "sequence": 1,
            "create_at": 1,
            "type": "collaboration",
            "name": "request",
            "data": {
                "turn_id": "t1",
                "request_id": "r1",
                "call_id": "req-child",
                "target": {"kind": "agent", "agent_id": "helper"},
                "prompt": "do work",
                "title": "Helper"
            }
        }),
    );
    c.event(
        "main",
        json!({
            "id": "del-child",
            "sequence": 2,
            "create_at": 1,
            "type": "collaboration",
            "name": "delivered",
            "data": {
                "op_event_id": "req-child",
                "status": "ok",
                "agent_id": "helper",
                "session_id": "member-1"
            }
        }),
    );
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["sessionId"] == "session"
            && f["params"]["update"]["sessionUpdate"] == "subagent_update"
            && f["params"]["update"]["sessionId"] == child
    })
    .await;

    let requests = [
        (3, "session/fork", json!({"sessionId": child, "cwd": cwd})),
        (
            4,
            "session/fork",
            json!({
                "sessionId": child,
                "cwd": cwd,
                "_meta": {"ai.lody/fork_at_turn": {"turnId": "t1"}}
            }),
        ),
        (
            5,
            "_lody/session/goal",
            json!({"sessionId": child, "action": "set", "objective": "Nope"}),
        ),
        (
            6,
            "_lody/session/goal",
            json!({"sessionId": child, "action": "clear"}),
        ),
    ];
    for (id, method, params) in requests {
        h.request(id, method, params).await;
        let (reply, _) = drive_until_reply(&mut h, &mut c, id, &server, |_, call| {
            panic!("child session {method} must not invoke backend RPC: {call}");
        })
        .await;
        assert_eq!(reply["error"]["code"], -32602, "{method}: {reply}");
    }

    h.finish().await;
}

async fn fork_with_in_flight_catchup_reads()
-> (Harness, Controls, ExtServer, Value, Value, Vec<Value>) {
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let server = ExtServer::default();
    let (mut h, mut c, _) = init_ext(
        Some(json!({
            "ai.lody/goal": {"version": 1},
            "ai.lody/session_title": {"version": 1},
        })),
        false,
        &server,
    )
    .await;
    h.request(2, "session/fork", json!({"sessionId": "src", "cwd": cwd}))
        .await;
    let mut goal = None;
    let mut usage = None;
    let mut seen = Vec::new();
    let mut forked = false;
    let mut attach_count = 0usize;
    while !forked || goal.is_none() || usage.is_none() {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.summaries" | "session.list" => {
                        c.ok(&call, json!([{"sessionId": "src", "cwd": cwd}]));
                    }
                    "session.turn.get" => {
                        c.ok(
                            &call,
                            json!({"branchId": "main", "through": 4, "turn": null}),
                        );
                    }
                    "session.fork" => c.ok(&call, json!({"sessionId": "session"})),
                    "session.attach" => {
                        attach_count += 1;
                        c.ok(
                            &call,
                            json!({
                                "sequence": 4,
                                "title": "old title",
                                "titleRevision": 1,
                                "titleSource": "manual",
                                "model": {"providerId": "p1", "modelId": "shared"}
                            }),
                        );
                    }
                    "session.branches" => c.ok(&call, single_branch_directory(4)),
                    "session.history" => c.ok(&call, page(4, json!([]))),
                    "session.goal.get" => goal = Some(call),
                    "session.context.usage" => usage = Some(call),
                    _ => assert!(server.answer_call(&c, &call), "{call}"),
                }
            }
            frame = h.frame() => {
                if frame["id"] == 2 {
                    assert_eq!(frame["result"]["sessionId"], "session");
                    forked = true;
                } else {
                    seen.push(frame);
                }
            }
        }
    }
    assert_eq!(attach_count, 2);
    (h, c, server, goal.unwrap(), usage.unwrap(), seen)
}

#[tokio::test]
async fn v2_branch_switch_clears_goal_even_after_previous_read_failed() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 1,
        "goal": {"objective": "only main", "status": {"kind": "active"}, "evaluator": false}
    })));
    c.event(
        "main",
        goal_input(
            1,
            "<dim-goal kind=\"state\" status=\"active\">only main</dim-goal>",
        ),
    );
    drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["_meta"]["ai.lody/goal"]["objective"] == "only main"
    })
    .await;

    c.event(
        "main",
        goal_input(
            2,
            "<dim-goal kind=\"state\" status=\"active\">updated main</dim-goal>",
        ),
    );
    let stale = c.call("session.goal.get").await;
    c.reject(&stale, "temporarily_unavailable");
    h.request(12, "session/list", json!({})).await;
    let (_, before) = drive_until_reply(&mut h, &mut c, 12, &server, |c, call| {
        assert_ne!(call["method"], "session.goal.get", "{call}");
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;

    h.request(
        3,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "pause"}}
        }),
    )
    .await;
    assert!(h.answer(3).await["result"]["messageId"].is_string());
    let held = c.call("session.goal.pause").await;

    c.event("main", changed("child", 3));
    let mut failed = false;
    let mut updates = before;
    while !failed {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.turn.get" => {
                        c.ok(&call, json!({"branchId": "child", "through": 2, "turn": null}));
                    }
                    "session.history" => c.ok(&call, page(2, json!([]))),
                    "session.branches" => c.ok(
                        &call,
                        json!({
                            "defaultBranchId": "child",
                            "branches": [{"branchId": "child", "head": 2, "state": "open"}]
                        }),
                    ),
                    "session.goal.get" => {
                        assert_eq!(call["params"]["branchId"], "child");
                        c.reject(&call, "temporarily_unavailable");
                        failed = true;
                    }
                    _ => assert!(server.answer_call(&c, &call), "{call}"),
                }
            }
            frame = h.frame() => updates.push(frame),
        }
    }

    c.ok(&held, json!({"sequence": 4}));
    loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                if call["method"] == "session.goal.get" && call["params"]["branchId"] == "main" {
                    c.ok(
                        &call,
                        json!({
                            "branchId": "main",
                            "through": 4,
                            "goal": {
                                "objective": "updated main",
                                "status": {"kind": "paused", "reason": "user"},
                                "evaluator": false
                            }
                        }),
                    );
                } else {
                    assert!(server.answer_call(&c, &call), "{call}");
                }
            }
            frame = h.frame() => {
                let idle = frame["params"]["update"]["state"] == "idle";
                updates.push(frame);
                if idle {
                    break;
                }
            }
        }
    }

    server.goal = Some(Ok(json!({"branchId": "child", "through": 9, "goal": null})));
    c.event(
        "child",
        json!({
            "id": "u",
            "sequence": 3,
            "create_at": 1,
            "type": "input",
            "name": "message",
            "data": {"user": {"content": [{"type": "text", "text": "child question"}]}}
        }),
    );
    c.event("child", terminal("u", 4, "applied"));
    c.event("child", turn("child-turn", 5, None));
    c.event("child", consumed_event(6, "u"));
    c.event("child", model_start_event("child-turn", 7));
    c.event(
        "child",
        json!({
            "id": "end",
            "sequence": 8,
            "create_at": 1,
            "type": "step",
            "name": "model-output-end",
            "data": {
                "turn_id": "child-turn",
                "request_id": "r7",
                "status": "completed",
                "finish_reason": "end_turn"
            }
        }),
    );
    c.event("child", turn("child-turn", 9, Some("done")));
    let (_, frames) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["state"] == "idle"
    })
    .await;
    updates.extend(frames);
    h.request(4, "session/list", json!({})).await;
    let (_, more) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    updates.extend(more);
    let goals: Vec<_> = updates
        .iter()
        .filter_map(|f| f["params"]["update"]["_meta"].get("ai.lody/goal"))
        .collect();
    assert_eq!(goals, vec![&Value::Null], "{goals:?}");
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_failed_catchup_goal_read_recovers_on_next_event() {
    let (mut h, mut c, mut server, goal, usage, mut seen) =
        fork_with_in_flight_catchup_reads().await;
    c.frames
        .send(title_notice(2, Some("new title"), Some("manual")))
        .unwrap();
    c.event(
        "main",
        goal_input(
            5,
            "<dim-goal kind=\"state\" status=\"active\">new</dim-goal>",
        ),
    );
    c.event("main", turn("A", 6, None));
    c.event("main", turn("A", 7, Some("done")));
    let (idle, frames) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["state"] == "idle"
    })
    .await;
    seen.extend(frames);
    seen.push(idle);

    c.ok(
        &goal,
        json!({
            "branchId": "main",
            "through": 4,
            "goal": {"objective": "old", "status": {"kind": "active"}, "evaluator": false}
        }),
    );
    c.ok(
        &usage,
        json!({"estimatedInputTokens": 120.0, "contextWindow": 1000.0}),
    );
    let mut failed = false;
    let mut usage_sent = false;
    while !failed || !usage_sent {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.goal.get" => {
                        c.reject(&call, "temporarily_unavailable");
                        failed = true;
                    }
                    "session.context.usage" => {
                        assert!(server.answer_call(&c, &call));
                        usage_sent = true;
                    }
                    _ => assert!(server.answer_call(&c, &call), "{call}"),
                }
            }
            frame = h.frame() => seen.push(frame),
        }
    }

    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 9,
        "goal": {"objective": "new", "status": {"kind": "active"}, "evaluator": false}
    })));
    h.request(3, "session/list", json!({})).await;
    let (_, trail) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        assert_ne!(
            call["method"], "session.goal.get",
            "failed catch-up read must wait for next event: {call}"
        );
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    seen.extend(trail);

    server.usage = Some(Ok(
        json!({"estimatedInputTokens": 130.0, "contextWindow": 1000.0}),
    ));
    c.event("main", turn("B", 8, None));
    c.event("main", turn("B", 9, Some("done")));
    let mut saw_new_goal = false;
    let mut saw_new_usage = false;
    while !saw_new_goal || !saw_new_usage {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                assert!(server.answer_call(&c, &call), "{call}");
            }
            frame = h.frame() => {
                let u = &frame["params"]["update"];
                if u["_meta"]["ai.lody/goal"]["objective"] == "new" {
                    saw_new_goal = true;
                }
                if u["used"] == 130 {
                    saw_new_usage = true;
                }
                seen.push(frame);
            }
        }
    }
    h.request(4, "session/list", json!({})).await;
    let (_, trail) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    seen.extend(trail);

    let goals: Vec<_> = seen
        .iter()
        .filter_map(|f| f["params"]["update"]["_meta"].get("ai.lody/goal"))
        .collect();
    let titles: Vec<_> = seen
        .iter()
        .filter_map(|f| f["params"]["update"].get("title"))
        .collect();
    assert_eq!(
        goals.last().and_then(|g| g["objective"].as_str()),
        Some("new"),
        "{goals:?}"
    );
    assert_eq!(titles, vec![&json!("old title"), &json!("new title")]);
    h.finish().await;
}

#[tokio::test]
async fn v2_direct_goal_control_times_out_stalled_post_write_read() {
    let (mut h, mut c, server) = open_declared_ext().await;
    h.request(
        3,
        "_lody/session/goal",
        json!({"sessionId": "session", "action": "clear"}),
    )
    .await;
    c.answer("session.goal.clear", json!({"sequence": 1})).await;
    let held = c.call("session.goal.get").await;

    h.request(4, "session/close", json!({"sessionId": "session"}))
        .await;
    let (closed, during_close) =
        drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
            match call["method"].as_str().unwrap_or_default() {
                "session.list" => {
                    c.ok(
                        &call,
                        json!([{"sessionId": "session", "cwd": "/tmp", "attachedClients": 1}]),
                    );
                    true
                }
                "session.branches" => {
                    c.ok(&call, single_branch_directory(2));
                    true
                }
                "session.turn.get" => {
                    c.ok(
                        &call,
                        json!({"branchId": "main", "through": 2, "turn": null}),
                    );
                    true
                }
                "session.stop" | "session.idle" => {
                    c.ok(&call, json!({}));
                    true
                }
                "session.goal.pause" => {
                    c.ok(&call, json!({"sequence": 2}));
                    true
                }
                "session.goal.get" => {
                    c.ok(
                        &call,
                        json!({
                            "branchId": "main",
                            "through": 2,
                            "goal": {
                                "objective": "Closed mid-flight",
                                "status": {"kind": "active"},
                                "evaluator": false
                            }
                        }),
                    );
                    true
                }
                _ => false,
            }
        })
        .await;
    assert!(closed["result"].is_object(), "{closed}");

    let reply = match during_close.into_iter().find(|f| f["id"] == 3) {
        Some(frame) => frame,
        None => tokio::time::timeout(Duration::from_secs(30), h.reply(3))
            .await
            .expect("direct goal control must finish after post-write read timeout"),
    };
    assert_eq!(reply["error"]["code"], -32001, "{reply}");
    drop(held);
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_stalled_first_goal_read_does_not_block_later_goal_updates() {
    let (mut h, mut c, mut server, held_goal, usage, _) = fork_with_in_flight_catchup_reads().await;
    assert!(server.answer_call(&c, &usage));
    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 8,
        "goal": {"objective": "latest", "status": {"kind": "active"}, "evaluator": false}
    })));
    c.event(
        "main",
        goal_input(
            5,
            "<dim-goal kind=\"state\" status=\"active\">next</dim-goal>",
        ),
    );
    c.event(
        "main",
        goal_input(
            6,
            "<dim-goal kind=\"state\" status=\"active\">latest</dim-goal>",
        ),
    );
    c.event("main", turn("A", 7, None));
    c.event("main", turn("A", 8, Some("done")));
    let (idle, frames) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["state"] == "idle"
    })
    .await;
    assert_eq!(idle["params"]["update"]["state"], "idle");
    let is_latest =
        |f: &Value| f["params"]["update"]["_meta"]["ai.lody/goal"]["objective"] == "latest";
    if !frames.iter().any(is_latest) {
        let (updated, _) = tokio::time::timeout(
            Duration::from_secs(30),
            drive_until_frame(&mut h, &mut c, &server, is_latest),
        )
        .await
        .expect("latest goal must arrive once stalled initial read times out");
        assert_eq!(
            updated["params"]["update"]["_meta"]["ai.lody/goal"]["objective"],
            "latest"
        );
    }
    drop(held_goal);
    h.finish().await;
}

#[tokio::test]
async fn v2_failed_goal_read_does_not_loop_without_new_events() {
    let (mut h, mut c, mut server) = open_declared_ext().await;
    h.unkeyed(3, "hi").await;
    c.queued("u1", 1).await;
    c.event("main", terminal("u1", 2, "applied"));
    c.event("main", turn("t1", 3, None));
    c.event("main", consumed_event(4, "u1"));
    assert_eq!(h.reply(3).await["result"]["messageId"], "u1");

    c.event(
        "main",
        goal_input(
            5,
            "<dim-goal kind=\"state\" status=\"active\">pending</dim-goal>",
        ),
    );
    let first = c.call("session.goal.get").await;
    c.reject(&first, "temporarily_unavailable");

    for id in [4, 5] {
        h.request(id, "session/list", json!({})).await;
        let (list, _) = drive_until_reply(&mut h, &mut c, id, &server, |c, call| {
            assert_ne!(
                call["method"], "session.goal.get",
                "failed goal read must not loop without a new event: {call}"
            );
            if call["method"] == "session.list" {
                c.ok(&call, json!([]));
                return true;
            }
            false
        })
        .await;
        assert!(list["result"]["sessions"].is_array(), "{list}");
    }

    c.event("main", turn("t1", 6, Some("done")));
    let mut goal_calls = 0usize;
    while goal_calls == 0 {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                assert_ne!(
                    call["method"], "session.suggestion.request",
                    "suggestion must not run while goal read is stale: {call}"
                );
                if call["method"] == "session.goal.get" {
                    goal_calls += 1;
                    c.reject(&call, "temporarily_unavailable");
                } else {
                    assert!(server.answer_call(&c, &call), "{call}");
                }
            }
            _ = h.frame() => {}
        }
    }

    for id in [6, 7] {
        h.request(id, "session/list", json!({})).await;
        let (list, _) = drive_until_reply(&mut h, &mut c, id, &server, |c, call| {
            assert_ne!(
                call["method"], "session.goal.get",
                "failed TurnEnd goal read must not loop without a new event: {call}"
            );
            assert_ne!(
                call["method"], "session.suggestion.request",
                "suggestion must not wake a failed goal read: {call}"
            );
            if call["method"] == "session.list" {
                c.ok(&call, json!([]));
                return true;
            }
            false
        })
        .await;
        assert!(list["result"]["sessions"].is_array(), "{list}");
    }

    server.goal = Some(Ok(json!({
        "branchId": "main",
        "through": 7,
        "goal": {"objective": "recovered", "status": {"kind": "active"}, "evaluator": false}
    })));
    c.event("main", turn("t2", 7, None));
    let (recovered, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["_meta"]["ai.lody/goal"]["objective"] == "recovered"
    })
    .await;
    assert_eq!(
        recovered["params"]["update"]["_meta"]["ai.lody/goal"]["objective"],
        "recovered"
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_queues_immediate_direct_goal_control_during_catchup() {
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let mut server = ExtServer {
        goal: Some(Ok(json!({
            "branchId": "main",
            "through": 4,
            "goal": {
                "objective": "Forked goal",
                "status": {"kind": "active"},
                "evaluator": false
            }
        }))),
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(
        Some(json!({"ai.lody/goal": {"version": 1}})),
        false,
        &server,
    )
    .await;

    h.request(2, "session/fork", json!({"sessionId": "src", "cwd": cwd}))
        .await;
    let (forked, _) = drive_until_reply(&mut h, &mut c, 2, &server, |c, call| match call["method"]
        .as_str()
        .unwrap_or_default()
    {
        "session.summaries" | "session.list" => {
            c.ok(&call, json!([{"sessionId": "src", "cwd": cwd}]));
            true
        }
        "session.turn.get" => {
            c.ok(
                &call,
                json!({"branchId": "main", "through": 4, "turn": null}),
            );
            true
        }
        "session.fork" => {
            c.ok(&call, json!({"sessionId": "fork-goal"}));
            true
        }
        "session.attach" => {
            c.ok(
                &call,
                json!({"sequence": 4, "model": {"providerId": "p1", "modelId": "shared"}}),
            );
            true
        }
        "session.branches" => {
            c.ok(&call, single_branch_directory(4));
            true
        }
        _ => false,
    })
    .await;
    assert_eq!(forked["result"]["sessionId"], "fork-goal", "{forked}");

    let catchup_attach = c.call("session.attach").await;
    assert_eq!(catchup_attach["params"]["sessionId"], "fork-goal");

    h.request(
        3,
        "_lody/session/goal",
        json!({"sessionId": "fork-goal", "action": "pause"}),
    )
    .await;
    h.request(4, "session/list", json!({})).await;
    let (list, while_held) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        assert_ne!(
            call["method"], "session.goal.pause",
            "goal control must wait for post-fork catch-up: {call}"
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
        !while_held.iter().any(|f| f["id"] == 3),
        "goal control must stay queued during post-fork catch-up: {while_held:?}"
    );

    c.ok(
        &catchup_attach,
        json!({"sequence": 4, "model": {"providerId": "p1", "modelId": "shared"}}),
    );
    let paused_goal = json!({
        "branchId": "main",
        "through": 5,
        "goal": {
            "objective": "Forked goal",
            "status": {"kind": "paused", "reason": "user"},
            "evaluator": false
        }
    });
    let mut paused = false;
    let (reply, frames) = drive_until_reply(&mut h, &mut c, 3, &server, |c, call| {
        match call["method"].as_str().unwrap_or_default() {
            "session.branches" => {
                c.ok(&call, single_branch_directory(4));
                true
            }
            "session.history" => {
                c.ok(&call, page(4, json!([])));
                true
            }
            "session.goal.pause" => {
                assert_eq!(call["params"]["sessionId"], "fork-goal");
                paused = true;
                c.ok(&call, json!({"sequence": 5}));
                true
            }
            "session.goal.get" if paused => {
                c.ok(&call, paused_goal.clone());
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(paused);
    assert_eq!(
        reply["result"]["goal"]["objective"], "Forked goal",
        "{reply}"
    );
    assert_eq!(reply["result"]["goal"]["status"], "paused", "{reply}");
    server.goal = Some(Ok(paused_goal));
    let saw_paused = frames.iter().any(|f| {
        f["params"]["sessionId"] == "fork-goal"
            && f["params"]["update"]["_meta"]["ai.lody/goal"]["status"] == "paused"
    });
    if !saw_paused {
        drive_until_frame(&mut h, &mut c, &server, |f| {
            f["params"]["sessionId"] == "fork-goal"
                && f["params"]["update"]["_meta"]["ai.lody/goal"]["status"] == "paused"
        })
        .await;
    }
    h.finish().await;
}

#[tokio::test]
async fn v2_goal_resume_precheck_times_out_and_unblocks_queue() {
    let (mut h, mut c, server) = open_declared_ext().await;
    h.request(
        3,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "resume"}}
        }),
    )
    .await;
    assert!(h.answer(3).await["result"]["messageId"].is_string());
    let held = c.call("session.goal.get").await;

    h.request(
        4,
        "session/prompt",
        json!({
            "sessionId": "session",
            "prompt": [],
            "_meta": {"ai.lody/goal_control": {"version": 1, "action": "clear"}}
        }),
    )
    .await;
    assert!(h.answer(4).await["result"]["messageId"].is_string());

    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert!(h.reply(5).await["result"].is_object());

    let clear = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            tokio::select! {
                call = timeout_at(c.deadline, c.native.recv()) => {
                    let call = call.unwrap().unwrap();
                    if call["method"] == "session.goal.clear" {
                        break call;
                    }
                    assert!(server.answer_call(&c, &call), "{call}");
                }
                _ = h.frame() => {}
            }
        }
    })
    .await
    .expect("resume precheck timeout must unblock queued goal clear");
    assert_eq!(clear["params"]["sessionId"], "session");
    c.ok(&clear, json!({"sequence": 1}));
    c.answer(
        "session.goal.get",
        json!({"branchId": "main", "through": 1, "goal": null}),
    )
    .await;
    let (idle, _) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "state_update"
            && f["params"]["update"]["state"] == "idle"
    })
    .await;
    assert_eq!(idle["params"]["update"]["stopReason"], "error", "{idle}");
    assert_eq!(
        idle["params"]["update"]["error"]["message"], "Timed out reading session goal",
        "{idle}"
    );
    drop(held);
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_queued_goal_control_fails_when_reconnected_attach_fails() {
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let server = ExtServer {
        goal: Some(Ok(json!({
            "branchId": "main",
            "through": 4,
            "goal": {
                "objective": "Forked goal",
                "status": {"kind": "active"},
                "evaluator": false
            }
        }))),
        ..Default::default()
    };
    let (mut h, mut c, _) = init_ext(
        Some(json!({"ai.lody/goal": {"version": 1}})),
        false,
        &server,
    )
    .await;

    h.request(2, "session/fork", json!({"sessionId": "src", "cwd": cwd}))
        .await;
    let mut attach_count = 0usize;
    let mut held_attach = None;
    let (forked, _) = drive_until_reply(&mut h, &mut c, 2, &server, |c, call| match call["method"]
        .as_str()
        .unwrap_or_default()
    {
        "session.summaries" | "session.list" => {
            c.ok(&call, json!([{"sessionId": "src", "cwd": cwd}]));
            true
        }
        "session.turn.get" => {
            c.ok(
                &call,
                json!({"branchId": "main", "through": 4, "turn": null}),
            );
            true
        }
        "session.fork" => {
            c.ok(&call, json!({"sessionId": "session"}));
            true
        }
        "session.attach" => {
            attach_count += 1;
            if attach_count == 2 {
                held_attach = Some(call);
                return true;
            }
            c.ok(
                &call,
                json!({"sequence": 4, "model": {"providerId": "p1", "modelId": "shared"}}),
            );
            true
        }
        "session.branches" => {
            c.ok(&call, single_branch_directory(4));
            true
        }
        _ => false,
    })
    .await;
    assert_eq!(forked["result"]["sessionId"], "session", "{forked}");
    let catchup_attach = match held_attach {
        Some(call) => call,
        None => c.call("session.attach").await,
    };
    assert_eq!(catchup_attach["params"]["sessionId"], "session");

    h.request(
        3,
        "_lody/session/goal",
        json!({"sessionId": "session", "action": "pause"}),
    )
    .await;
    h.request(4, "session/list", json!({})).await;
    let (list, while_held) = drive_until_reply(&mut h, &mut c, 4, &server, |c, call| {
        assert_ne!(call["method"], "session.goal.pause", "{call}");
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    assert!(list["result"]["sessions"].is_array(), "{list}");
    assert!(
        !while_held.iter().any(|f| f["id"] == 3),
        "goal control must stay queued during post-fork catch-up: {while_held:?}"
    );

    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");

    let mut attempts = 0usize;
    let mut answered = None;
    while attempts < 5 {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                assert_ne!(call["method"], "session.goal.pause", "{call}");
                if call["method"] == "session.attach" {
                    attempts += 1;
                    c.frames
                        .send(json!({
                            "jsonrpc": "2.0",
                            "id": call["id"],
                            "error": {
                                "code": -32602,
                                "message": "Invalid cwd",
                                "data": {"appError": "invalid_params"}
                            }
                        }))
                        .unwrap();
                    if attempts == 2 {
                        h.cancel_request(3).await;
                    }
                } else {
                    assert!(server.answer_call(&c, &call), "{call}");
                }
            }
            frame = h.frame() => {
                if frame["id"] == 3 {
                    answered = Some(frame);
                    break;
                }
            }
        }
    }
    let reply = answered.expect("queued post-fork goal control must fail when reconnect fails");
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    h.finish().await;
}

#[tokio::test]
async fn cancelled_resume_delivers_the_held_suggestion_clear_once() {
    let (mut h, mut c, server) = open_declared_ext().await;
    h.unkeyed(4, "mine").await;
    c.queued("mine", 1).await;
    c.event("main", terminal("mine", 2, "applied"));
    assert_eq!(h.reply(4).await["result"]["messageId"], "mine");
    c.event("main", turn("own", 3, None));
    c.event("main", consumed_event(4, "mine"));
    c.event("main", model_start_event("own", 5));
    c.event("main", turn("own", 6, Some("done")));
    let offered = loop {
        tokio::select! {
            call = timeout_at(c.deadline,c.native.recv()) => {
                let call = call.unwrap().unwrap();
                if call["method"] == "session.suggestion.request" {
                    assert_eq!(call["params"]["turnId"], "own");
                    c.ok(&call, json!({"accepted":true}));
                    c.frames.send(suggestion_notice("own","offer",Some("Continue?"))).unwrap();
                } else {
                    assert!(server.answer_call(&c, &call), "{call}");
                }
            }
            frame = h.frame() => if frame["method"] == "_lody/session/prompt_suggestion" {
                break frame;
            }
        }
    };
    assert_eq!(offered["params"]["result"]["text"], "Continue?");

    h.request(
        3,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    loop {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        match call["method"].as_str() {
            Some("session.attach") => c.ok(&call, json!({"sequence":6})),
            Some("session.branches") => c.ok(&call, single_branch_directory(6)),
            Some("session.goal.get") => break,
            _ => assert!(server.answer_call(&c, &call), "{call}"),
        }
    }
    c.event(
        "main",
        input(
            &json!({"params":{"submissionId":"other-client"}}),
            "foreign",
            7,
        ),
    );
    c.event("main", terminal("foreign", 8, "applied"));
    c.frames
        .send(suggestion_notice("own", "cleared", None))
        .unwrap();
    c.event("main", turn("other", 9, None));
    c.event("main", consumed_event(10, "foreign"));
    c.event("main", turn("other", 11, Some("done")));
    h.request(5, "session/list", json!({})).await;
    let (_, before) = drive_until_reply(&mut h, &mut c, 5, &server, |c, call| {
        if call["method"] == "session.list" {
            c.ok(&call, json!([]));
            return true;
        }
        false
    })
    .await;
    h.cancel_request(3).await;
    let (reply, during) = drive_until_reply(&mut h, &mut c, 3, &server, |_, _| false).await;
    assert_eq!(reply["error"]["code"], -32800);
    let (_, after) = drive_until_frame(&mut h, &mut c, &server, |f| {
        f["params"]["update"]["sessionUpdate"] == "usage_update"
    })
    .await;
    assert!(
        after
            .iter()
            .any(|f| f["params"]["update"]["stopReason"] == "end_turn")
    );
    let clears: Vec<_> = before
        .iter()
        .chain(&during)
        .chain(&after)
        .filter(|f| f["method"] == "_lody/session/prompt_suggestion")
        .collect();
    assert_eq!(clears.len(), 1);
    assert_eq!(clears[0]["params"]["sourceTurnId"], "own");
    assert_eq!(
        clears[0]["params"]["result"].get("text"),
        Some(&Value::Null)
    );
    h.finish().await;
}
