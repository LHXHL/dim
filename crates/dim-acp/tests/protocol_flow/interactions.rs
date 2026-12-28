use super::*;

const PERMISSION: &str = "session/request_permission";
const FORM: &str = "elicitation/create";
const DETAIL: &str = "session.collaboration.approval.get";

async fn client(v2: bool, capability: Value) -> (Harness, Controls) {
    let (mut h, mut c) = start_with(Daemon::Script, v2, 64 * 1024, String::new()).await;
    let params = if v2 {
        json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"},
            "capabilities":{"elicitation":capability}})
    } else {
        json!({"protocolVersion":1,"clientCapabilities":{"elicitation":capability}})
    };
    let init = h.initialize(1, params).await;
    assert_eq!(
        init["result"]["protocolVersion"],
        if v2 { 2 } else { 1 },
        "{init}"
    );
    h.request(2, "session/new", json!({"cwd":"/tmp","mcpServers":[]}))
        .await;
    c.answer("session.create", json!({"sessionId":"session"}))
        .await;
    c.answer(
        "session.attach",
        json!({"sequence":8,"origin":"acp",
        "model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":8,"turn":null}),
    )
    .await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    (h, c)
}

fn approval(id: &str, name: &str, input: Value) -> Value {
    json!({"sessionId":"session","branchId":"main","requestId":format!("approval-{id}"),"env":"local",
        "source":{"kind":"tool","turn_id":"turn","request_id":"model","call_id":id},
        "call":{"name":name,"input":input},"reason":"Needs review"})
}

fn selected(id: &str) -> Value {
    json!({"outcome":{"outcome":"selected","optionId":id}})
}

fn ask(id: &str) -> Value {
    json!({"id":id,"name":"ask_user","input":{"questions":[
        {"question":"One?","options":[{"label":"A"},{"label":"B"}],"allowCustom":false},
        {"question":"Many?","multiSelect":true,"options":[{"label":"C"},{"label":"D"}]},
        {"question":"Other?","options":[{"label":"E"},{"label":"F"}]}
    ]}})
}

fn step(seq: u64, name: &str, mut data: Value) -> Value {
    data["turn_id"] = json!("turn");
    data["request_id"] = json!("model");
    json!({"id":format!("step-{seq}"),"sequence":seq,"create_at":1,
        "type":"step","name":name,"data":data})
}

fn batch(seq: u64, calls: Value) -> Value {
    step(seq, "tool-call", json!({"calls":calls}))
}

fn result(seq: u64, id: &str) -> Value {
    step(
        seq,
        "tool-result",
        json!({"call_event_id":"step-10",
        "results":[{"call_id":id,"result":{"content":"done"}}]}),
    )
}

impl Controls {
    fn notice(&self, method: &str, params: Value) {
        self.frames
            .send(json!({"jsonrpc":"2.0","method":method,"params":params}))
            .unwrap();
    }

    fn resolve(&self, request: &str, decision: &str) {
        self.notice(
            "approval.resolved",
            json!({"sessionId":"session","branchId":"main",
            "requestId":request,"decision":decision}),
        );
    }
}

impl Harness {
    async fn respond(&mut self, request: &Value, result: Value) {
        send(
            &mut self.writer,
            json!({"jsonrpc":"2.0","id":request["id"],"result":result}),
        )
        .await;
    }

    async fn interaction(&mut self, method: &str) -> Value {
        loop {
            let f = self.frame().await;
            if f["method"] != "session/update" {
                assert_eq!(f["method"], method, "{f}");
                return f;
            }
        }
    }

    async fn withdrawn(&mut self, request: &Value) {
        let f = self.frame().await;
        assert_eq!(f["method"], "$/cancel_request", "{f}");
        assert_eq!(f["params"]["requestId"], request["id"]);
    }

    async fn blocked(&mut self, method: &str) -> Value {
        let mut request = None;
        let mut waiting = false;
        while !waiting || request.is_none() {
            let f = self.frame().await;
            if f["method"] == "session/update" {
                let update = &f["params"]["update"];
                if update["sessionUpdate"] == "state_update" {
                    assert_eq!(update["state"], "requires_action", "{f}");
                    assert_eq!(update["background"], json!([]));
                    assert!(!waiting);
                    waiting = true;
                }
            } else {
                assert_eq!(f["method"], method, "{f}");
                assert!(request.replace(f).is_none());
            }
        }
        request.unwrap()
    }
}

#[tokio::test]
async fn approval_choices_and_native_decisions_match_across_versions() {
    let grant = json!({"path":"/outside/item","kind":"file","mode":"read"});
    let mut file = approval("file", "read", json!({"path":"/outside/item"}));
    file["grant"] = grant.clone();
    let mut resource = approval("resource", "request_resource_access", grant.clone());
    resource["grant"] = grant;
    let member = |id| approval(id, "member_approval_allow", json!({"approvalId":"route"}));
    let command = |id: &str, env: &str, cwd: Option<&str>| {
        let mut input = json!({"command":"echo ok"});
        if let Some(cwd) = cwd {
            input["cwd"] = json!(cwd);
        }
        let mut request = approval(id, "exec", input);
        request["env"] = json!(env);
        (request, "reject_once", None)
    };
    let rows = [
        (
            approval("tool", "confirm", json!({"key":"value"})),
            "allow_once",
            None,
        ),
        command("default", "local", None),
        command("relative", "local", Some("dir/../sub/.")),
        command("absolute", "local", Some("/dir/../work")),
        command("remote-default", "remote", None),
        command("remote-relative", "remote", Some("sub")),
        command("remote-absolute", "remote", Some("/work")),
        command("home", "local", Some("~/x")),
        command("home-windows", "local", Some(r"~\x")),
        (file, "allow_session", None),
        (resource, "allow_session", None),
        (
            member("member-tool"),
            "allow_once",
            Some(json!({"name":"read","input":{"path":"notes"}})),
        ),
        (
            member("member-command"),
            "allow_once",
            Some(json!({"name":"exec","input":{"command":"echo ok","cwd":"/work"}})),
        ),
    ];
    let mut baseline = Vec::new();
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2, json!({})).await;
        for (index, (params, choice, member)) in rows.iter().enumerate() {
            let id = params["requestId"].as_str().unwrap();
            let detail = json!({"state":"pending","approvalId":"route","descriptor":{
                "delegationId":"delegation","member":{"agentId":"reviewer","sessionId":"child",
                "branchId":"review"},"requestId":"private","call":member,"reason":"Check access"}});
            c.notice("approval.request", params.clone());
            if member.is_some() {
                c.answer(DETAIL, detail.clone()).await;
            }
            let frame = h.interaction(PERMISSION).await;
            let p = &frame["params"];
            if v2 {
                let _: agent_client_protocol::v2::schema::RequestPermissionRequest =
                    serde_json::from_value(p.clone()).unwrap();
                assert_eq!(p["sessionId"], "session");
                let description = p["description"].as_str().unwrap();
                let target = params["env"].as_str().unwrap();
                assert!(description.contains(target));
                let call = member.as_ref().unwrap_or(&params["call"]);
                if call["name"] == "exec" {
                    assert!(description.contains("echo ok"));
                    if let Some(path) = call["input"]["cwd"].as_str() {
                        assert!(description.contains(path));
                    }
                }
                assert!(description.contains("Needs review"));
                if member.is_some() {
                    assert!(description.contains("Check access"));
                    assert!(p["title"].as_str().unwrap().contains("reviewer"));
                }
                let subject = &p["subject"];
                let source = &params["source"];
                assert_ne!(source["call_id"], id);
                let tool_id = json!(["main", source["request_id"], source["call_id"]]).to_string();
                assert_eq!(subject["type"], "tool_call");
                assert_eq!(subject["toolCall"]["toolCallId"], tool_id);
                assert_eq!(subject["toolCall"]["rawInput"], params["call"]["input"]);
                assert_eq!(subject["toolCall"]["name"], params["call"]["name"]);
            }
            h.respond(&frame, selected(choice)).await;
            if member.is_some() {
                c.answer(DETAIL, detail).await;
            }
            let answer = c.call("approval.respond").await;
            let mut expected = json!({"sessionId":"session","branchId":"main","requestId":id,
                "decision":if *choice=="reject_once" {"deny"} else {"allow"}});
            if *choice == "allow_session" {
                expected["grantScope"] = json!("session");
            }
            assert_eq!(answer["params"], expected);
            let actual = (p["options"].clone(), answer["params"].clone());
            if v2 {
                assert_eq!(actual, baseline[index], "{id}");
            } else {
                baseline.push(actual);
            }
            c.ok(&answer, json!({}));
            c.resolve(id, expected["decision"].as_str().unwrap());
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn only_a_tool_source_can_supply_a_tool_call_id() {
    let (mut h, mut c) = client(true, json!({})).await;
    let mut missing = approval("missing", "confirm", json!({"key":"value"}));
    missing.as_object_mut().unwrap().remove("source");
    let mut host = approval("host", "confirm", json!({"key":"value"}));
    host["source"] = json!({"kind":"host","operation_id":"host"});
    let mut command = approval(
        "command",
        "exec",
        json!({"command":"echo ok","cwd":"/work"}),
    );
    command["source"] = json!({"kind":"user","operation_id":"user"});
    let mut remote = command.clone();
    remote["env"] = json!("remote");
    remote["requestId"] = json!("remote");
    for params in [missing, host, command, remote] {
        c.notice("approval.request", params.clone());
        let f = h.interaction(PERMISSION).await;
        let request = &f["params"];
        assert!(request["title"].is_string());
        let description = request["description"].as_str().unwrap();
        assert!(description.contains("Needs review"));
        assert!(request.get("subject").is_none(), "{request}");
        if params["call"]["name"] == "exec" {
            assert!(description.contains("echo ok"));
            assert!(description.contains("/work"));
        } else {
            assert!(description.contains("value"));
        }
        h.respond(&f, selected("reject_once")).await;
        let answer = c.call("approval.respond").await;
        assert_eq!(answer["params"]["requestId"], params["requestId"]);
        assert_eq!(answer["params"]["decision"], "deny");
        c.ok(&answer, json!({}));
        c.resolve(params["requestId"].as_str().unwrap(), "deny");
    }
    h.finish().await;
}

fn accepted_form() -> Value {
    json!({"action":"accept","content":{"q0":"A","q1":["C","D"],"custom2":"typed"}})
}

#[tokio::test]
async fn session_forms_share_question_order_and_answer_rules() {
    let mut baseline = None;
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2, json!({"form":{}})).await;
        c.event("main", batch(10, json!([ask("ask")])));
        let form = h.interaction(FORM).await;
        let p = &form["params"];
        if v2 {
            let _: agent_client_protocol::v2::schema::CreateElicitationRequest =
                serde_json::from_value(p.clone()).unwrap();
            assert_eq!(p, baseline.as_ref().unwrap());
        } else {
            baseline = Some(p.clone());
        }
        assert_eq!(p["sessionId"], "session");
        assert_eq!(p["toolCallId"], json!(["main", "model", "ask"]).to_string());
        assert_eq!(p["requestedSchema"]["required"], json!(["q0"]));
        h.respond(&form, accepted_form()).await;
        let answer = c.call("session.question.respond").await;
        assert_eq!(
            answer["params"],
            json!({"sessionId":"session","branchId":"main",
            "requestId":"model","callId":"ask","answers":[
            {"questionId":"1","selected":["A"]},{"questionId":"2","selected":["C","D"]},
            {"questionId":"3","selected":[],"custom":"typed"}]})
        );
        c.ok(&answer, json!({}));
        c.event("main", result(11, "ask"));
        h.finish().await;
    }
}

#[tokio::test]
async fn only_explicit_form_support_prompts_and_an_unknown_action_declines() {
    for capability in [
        Value::Null,
        json!({}),
        json!({"form":null}),
        json!({"url":{}}),
    ] {
        let (mut h, mut c) = client(true, capability).await;
        c.event("main", turn("turn", 9, None));
        h.state("running").await;
        c.event("main", batch(10, json!([ask("ask")])));
        c.event("main", result(11, "ask"));
        h.state("requires_action").await;
        h.state("running").await;
        h.barrier(&mut c, 3).await;
        h.finish().await;
    }
    let (mut h, mut c) = client(true, json!({"form":{}})).await;
    c.event("main", batch(10, json!([ask("ask")])));
    let form = h.interaction(FORM).await;
    h.respond(
        &form,
        json!({"action":"later","content":accepted_form()["content"]}),
    )
    .await;
    let answer = c.call("session.question.respond").await;
    assert_eq!(answer["params"]["declined"], true);
    assert!(answer["params"].get("answers").is_none());
    c.ok(&answer, json!({}));
    h.finish().await;
}

async fn waiting_pair() -> (Harness, Controls, Value, Value) {
    let (mut h, c) = client(true, json!({"form":{}})).await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    c.event(
        "main",
        batch(
            10,
            json!([ask("ask"),{"id":"call","name":"confirm","input":{}}]),
        ),
    );
    let form = h.frame().await;
    assert_eq!(form["method"], FORM);
    assert_eq!(
        form["params"]["toolCallId"],
        json!(["main", "model", "ask"]).to_string()
    );
    c.notice("approval.request", approval("call", "confirm", json!({})));
    let permission = h.blocked(PERMISSION).await;
    assert_eq!(
        permission["params"]["subject"]["toolCall"]["toolCallId"],
        json!(["main", "model", "call"]).to_string()
    );
    (h, c, form, permission)
}

#[tokio::test]
async fn only_the_last_settlement_resumes_a_blocked_turn_and_content_follows_running() {
    let (mut h, mut c, form, permission) = waiting_pair().await;
    c.event("main", compacting(11));
    h.state("running").await;
    c.event("main", compacted(12, 11, "completed"));
    h.state("requires_action").await;
    h.respond(&permission, selected("reject_once")).await;
    let denial = c.call("approval.respond").await;
    assert_eq!(denial["params"]["decision"], "deny");
    c.ok(&denial, json!({}));
    c.resolve("approval-call", "deny");
    c.event("main", result(13, "call"));
    h.respond(&form, accepted_form()).await;
    c.answer("session.question.respond", json!({})).await;
    c.event("main", result(14, "ask"));
    assert_eq!(h.frame().await["params"]["update"]["state"], "running");
    c.event("main", step(15, "text", json!({"delta":"continued"})));
    assert_eq!(
        h.frame().await["params"]["update"]["content"]["text"],
        "continued"
    );
    c.event("main", turn("turn", 16, Some("done")));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.finish().await;
}

#[tokio::test]
async fn cancel_and_close_withdraw_both_requests_before_idle_and_ignore_late_answers() {
    for close in [false, true] {
        let (mut h, mut c, form, permission) = waiting_pair().await;
        if close {
            h.request(3, "session/close", json!({"sessionId":"session"}))
                .await;
            c.answer("session.close", json!({})).await;
            c.notice("session.closed", json!({"sessionId":"session"}));
        } else {
            h.cancel().await;
            c.answer("session.stop", json!({})).await;
            c.event("main", result(11, "ask"));
            c.resolve("approval-call", "deny");
            c.event("main", turn("turn", 12, Some("cancelled")));
        }
        let mut ids = vec![form["id"].clone(), permission["id"].clone()];
        for _ in 0..2 {
            let f = h.frame().await;
            assert_eq!(f["method"], "$/cancel_request", "{f}");
            let i = ids
                .iter()
                .position(|id| id == &f["params"]["requestId"])
                .unwrap();
            ids.remove(i);
        }
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        if close {
            assert_eq!(h.frame().await["id"], 3);
        }
        h.respond(&permission, selected("allow_once")).await;
        h.respond(&form, accepted_form()).await;
        h.barrier(&mut c, 4).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn another_client_can_settle_both_prompts_without_accepting_a_late_grant() {
    let (mut h, mut c, form, permission) = waiting_pair().await;
    c.resolve("approval-call", "deny");
    h.withdrawn(&permission).await;
    h.respond(&permission, selected("allow_once")).await;
    c.event("main", result(11, "ask"));
    h.withdrawn(&form).await;
    h.respond(&form, accepted_form()).await;
    h.state("running").await;
    h.barrier(&mut c, 3).await;
    h.finish().await;
}

#[tokio::test]
async fn cancellation_leaves_another_branch_request_open_without_blocking_foreground_work() {
    let (mut h, mut c) = client(true, json!({})).await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    let mut other = approval("call", "confirm", json!({}));
    other["branchId"] = json!("other");
    c.notice("approval.request", other);
    let request = h.frame().await;
    assert_eq!(request["method"], PERMISSION);
    h.cancel().await;
    c.answer("session.stop", json!({})).await;
    c.event("main", turn("turn", 10, Some("cancelled")));
    assert_eq!(
        h.frame().await["params"]["update"]["stopReason"],
        "cancelled"
    );
    h.respond(&request, selected("reject_once")).await;
    let answer = c.call("approval.respond").await;
    assert_eq!(answer["params"]["branchId"], "other");
    assert_eq!(answer["params"]["decision"], "deny");
    c.ok(&answer, json!({}));
    h.finish().await;
}

#[tokio::test]
async fn a_lost_connection_withdraws_permission_and_only_the_reissued_request_can_be_answered() {
    let (mut h, mut c) = client(true, json!({})).await;
    let pending = approval("call", "confirm", json!({}));
    c.notice("approval.request", pending.clone());
    let first = h.interaction(PERMISSION).await;
    c.frames.send(json!("fixture")).unwrap();
    h.withdrawn(&first).await;
    c.attach("main").await;
    c.notice("approval.request", pending);
    let second = h.interaction(PERMISSION).await;
    assert_ne!(first["id"], second["id"]);
    h.respond(&first, selected("allow_once")).await;
    h.respond(&second, selected("reject_once")).await;
    let answer = c.call("approval.respond").await;
    assert_eq!(answer["params"]["decision"], "deny");
    c.ok(&answer, json!({}));
    h.barrier(&mut c, 3).await;
    h.finish().await;
}

#[tokio::test]
async fn unknown_outcomes_and_unoffered_options_never_authorize_a_call() {
    let (mut h, mut c) = client(true, json!({})).await;
    for (index, answer) in [
        selected("allow_session"),
        selected("allow_always"),
        json!({"outcome":{"outcome":"other","optionId":"allow_once"}}),
        json!({"outcome":{"outcome":"cancelled","optionId":"allow_once"}}),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("request-{index}");
        c.notice("approval.request", approval(&id, "confirm", json!({})));
        let f = h.interaction(PERMISSION).await;
        h.respond(&f, answer).await;
    }
    c.notice("approval.request", approval("last", "confirm", json!({})));
    let last = h.interaction(PERMISSION).await;
    h.respond(&last, selected("reject_once")).await;
    let denial = c.call("approval.respond").await;
    assert_eq!(denial["params"]["requestId"], "approval-last");
    assert_eq!(denial["params"]["decision"], "deny");
    c.ok(&denial, json!({}));
    h.barrier(&mut c, 3).await;
    h.finish().await;
}

#[tokio::test]
async fn a_refused_session_grant_is_explained_without_offering_it_again() {
    let (mut h, mut c) = client(true, json!({})).await;
    let mut file = approval("call", "read", json!({"path":"/outside/item"}));
    file["grant"] = json!({"path":"/outside/item","kind":"file","mode":"read"});
    c.notice("approval.request", file);
    let first = h.interaction(PERMISSION).await;
    h.respond(&first, selected("allow_session")).await;
    let grant = c.call("approval.respond").await;
    c.reject(&grant, "target changed");
    let retry = h.interaction(PERMISSION).await;
    assert_eq!(retry["params"]["subject"], first["params"]["subject"]);
    assert!(
        retry["params"]["description"]
            .as_str()
            .unwrap()
            .contains("target changed")
    );
    assert_eq!(retry["params"]["options"].as_array().unwrap().len(), 2);
    h.respond(&retry, selected("allow_session")).await;
    h.barrier(&mut c, 3).await;
    h.finish().await;
}

#[tokio::test]
async fn failed_close_reissues_only_the_requests_still_pending_on_the_server() {
    let (mut h, mut c, form, permission) = waiting_pair().await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    let close = c.call("session.close").await;
    let mut withdrawn = Vec::new();
    for _ in 0..2 {
        let f = h.frame().await;
        assert_eq!(f["method"], "$/cancel_request");
        withdrawn.push(f["params"]["requestId"].clone());
    }
    assert!(withdrawn.contains(&form["id"]));
    assert!(withdrawn.contains(&permission["id"]));
    c.event("main", result(11, "ask"));
    h.barrier(&mut c, 5).await;
    c.reject(&close, "busy");
    let mut replacement = None;
    let mut replied = false;
    while !replied || replacement.is_none() {
        let f = h.frame().await;
        match f["method"].as_str() {
            Some("session/update") => assert_eq!(f["params"]["update"]["state"], "requires_action"),
            Some(PERMISSION) => assert!(replacement.replace(f).is_none()),
            None if f["id"] == 3 => {
                assert_eq!(f["error"]["code"], -32001);
                replied = true;
            }
            _ => panic!("unexpected frame after close failed: {f}"),
        }
    }
    let replacement = replacement.unwrap();
    assert_ne!(replacement["id"], permission["id"]);
    h.respond(&permission, selected("allow_once")).await;
    h.respond(&form, accepted_form()).await;
    h.respond(&replacement, selected("reject_once")).await;
    let answer = c.call("approval.respond").await;
    assert_eq!(answer["params"]["decision"], "deny");
    c.ok(&answer, json!({}));
    c.resolve("approval-call", "deny");
    c.event("main", result(12, "call"));
    h.state("running").await;
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn only_a_current_turn_approval_can_resume_the_turn_once() {
    let (mut h, mut c, form, permission) = waiting_pair().await;
    let mut stale = approval("call", "confirm", json!({}));
    stale["requestId"] = json!("stale");
    stale["source"]["turn_id"] = json!("old");
    c.notice("approval.request", stale);
    let request = h.frame().await;
    assert_eq!(request["method"], PERMISSION);
    c.resolve("stale", "allow");
    h.withdrawn(&request).await;
    c.resolve("approval-call", "allow");
    h.withdrawn(&permission).await;
    c.resolve("approval-call", "deny");
    c.event("main", result(11, "call"));
    h.state("running").await;
    h.state("requires_action").await;
    c.event("main", result(12, "ask"));
    h.withdrawn(&form).await;
    h.state("running").await;
    h.barrier(&mut c, 3).await;
    h.finish().await;
}

#[tokio::test]
async fn only_denial_can_end_directly_in_idle_after_the_last_permission() {
    for denied in [true, false] {
        let (mut h, mut c) = client(true, json!({})).await;
        c.event("main", turn("turn", 9, None));
        h.state("running").await;
        c.event(
            "main",
            batch(10, json!([{"id":"call","name":"confirm","input":{}}])),
        );
        c.notice("approval.request", approval("call", "confirm", json!({})));
        let permission = h.blocked(PERMISSION).await;
        if denied {
            c.resolve("approval-call", "deny");
        } else {
            c.notice(
                "approval.cancelled",
                json!({"sessionId":"session","branchId":"main",
                "requestId":"approval-call","reason":"cancelled"}),
            );
        }
        c.event("main", turn("turn", 11, Some("cancelled")));
        h.withdrawn(&permission).await;
        if !denied {
            h.state("running").await;
        }
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        h.barrier(&mut c, 3).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn v2_displays_literal_fields_without_rewriting_the_original_input_or_v1_reason() {
    let reason = "  [review](example) <a>\n`````\nTarget environment: other  ";
    let name = "key\n```\nTool";
    let value = "ls *draft*\n`pwd`\\x  \n";
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2, json!({})).await;
        let input = json!({"path":"/outside/item", (name):value,"extra":[1,2]});
        let mut file = approval("file", "read", input.clone());
        file["grant"] = json!({"path":"/outside/item","kind":"file","mode":"read"});
        file["reason"] = json!(reason);
        c.notice("approval.request", file);
        let first = h.interaction(PERMISSION).await;
        let request = &first["params"];
        if v2 {
            let description = request["description"].as_str().unwrap();
            for field in ["local", reason, "read", name, value, "[1,2]"] {
                assert!(
                    description.contains(&format!("\n``````\n{field}\n``````")),
                    "{description}"
                );
            }
            assert_eq!(request["subject"]["toolCall"]["rawInput"], input);
        } else {
            assert_eq!(request["toolCall"]["content"][0]["content"]["text"], reason);
            assert_eq!(request["toolCall"]["rawInput"], input);
        }
        h.respond(&first, selected("reject_once")).await;
        c.answer("approval.respond", json!({})).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn untracked_permission_resumes_once_without_creating_a_runnable_tool() {
    for field in ["request_id", "call_id"] {
        let (mut h, mut c, form, permission) = waiting_pair().await;
        let mut external = approval("call", "confirm", json!({}));
        external["requestId"] = json!("external");
        external["source"][field] = json!("synthetic");
        c.notice("approval.request", external);
        let request = h.frame().await;
        assert_eq!(request["method"], PERMISSION);
        c.resolve("external", "allow");
        h.withdrawn(&request).await;
        c.resolve("approval-call", "deny");
        h.state("running").await;
        h.withdrawn(&permission).await;
        h.state("requires_action").await;
        c.event("main", result(11, "ask"));
        h.withdrawn(&form).await;
        h.state("running").await;
        h.barrier(&mut c, 3).await;
        h.finish().await;
    }
}

async fn active_history(c: &mut Controls, events: Vec<Value>) {
    let through = events.last().unwrap()["sequence"].as_u64().unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":through,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer(
        "session.history",
        json!({"through":through,"nextBefore":1,"nextAfter":through,"events":events}),
    )
    .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":through,
            "turn":{"turnId":"turn","sequence":9,"ended":false}}),
    )
    .await;
}

#[tokio::test]
async fn attach_waits_for_unfinished_tools_in_the_current_history_window() {
    let (mut h, mut c) = start_with(Daemon::Script, true, 64 * 1024, String::new()).await;
    h.initialize(
        1,
        json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
    )
    .await;
    h.request(
        2,
        "_test/attach",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    let calls = ["finished", "busy", "call"].map(|id| json!({"id":id,"name":"confirm","input":{}}));
    active_history(
        &mut c,
        vec![
            turn("turn", 9, None),
            batch(10, json!(calls)),
            result(11, "finished"),
        ],
    )
    .await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    c.notice("approval.request", approval("call", "confirm", json!({})));
    let permission = h.frame().await;
    assert_eq!(permission["method"], PERMISSION, "{permission}");
    h.request(3, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let barrier = h.frame().await;
    assert_eq!(barrier["id"], 3, "{barrier}");
    c.notice("approval.request", approval("busy", "confirm", json!({})));
    let busy = h.blocked(PERMISSION).await;
    c.resolve("approval-busy", "deny");
    h.withdrawn(&busy).await;
    c.resolve("approval-call", "allow");
    h.withdrawn(&permission).await;
    h.state("running").await;
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn reconnect_reports_running_before_replayed_progress_only_when_work_resumed() {
    for resumed in [true, false] {
        let (mut h, mut c) = client(true, json!({"form":{}})).await;
        let start = turn("turn", 9, None);
        let question = batch(10, json!([ask("ask")]));
        c.event("main", start.clone());
        h.state("running").await;
        c.event("main", question.clone());
        let form = h.blocked(FORM).await;
        c.frames.send(json!("fixture")).unwrap();
        h.withdrawn(&form).await;
        let mut events = vec![start, question];
        if resumed {
            let mut model = step(12, "model-start", json!({}));
            model["data"]["request_id"] = json!("next");
            let mut chunk = step(13, "text", json!({"delta":"offline progress"}));
            chunk["data"]["request_id"] = json!("next");
            events.extend([result(11, "ask"), model, chunk]);
        }
        active_history(&mut c, events).await;
        let mut updates = Vec::new();
        loop {
            let frame = h.frame().await;
            let update = &frame["params"]["update"];
            if let Some(value) = update["state"]
                .as_str()
                .or(update["content"]["text"].as_str())
            {
                updates.push(value.to_owned());
            }
            if update["sessionUpdate"] == "config_option_update" {
                break;
            }
        }
        if resumed {
            assert_eq!(updates, ["running", "offline progress"]);
        } else {
            assert!(updates.is_empty(), "{updates:?}");
        }
        h.finish().await;
    }
}
