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
    pub(super) async fn reject_answer(&self, call: &Value, code: &str) {
        let message = format!("{code}-{}", uuid::Uuid::new_v4());
        let (handled, release) = dim_acp::lookup_gate::install(format!("answer:{message}"));
        self.frames
            .send(json!({"jsonrpc":"2.0","id":call["id"],"error":{
                "code":-32000,"message":message,"data":{"appError":code}
            }}))
            .unwrap();
        timeout_at(self.deadline, handled)
            .await
            .expect("the gateway processes the rejected answer")
            .unwrap();
        release.send(()).unwrap();
    }

    fn notice(&self, method: &str, params: Value) {
        self.frames
            .send(json!({"jsonrpc":"2.0","method":method,"params":params}))
            .unwrap();
    }

    fn resolve(&self, request: &str, decision: &str) {
        self.resolve_on("main", request, decision);
    }

    fn resolve_on(&self, branch: &str, request: &str, decision: &str) {
        self.notice(
            "approval.resolved",
            json!({"sessionId":"session","branchId":branch,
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

    async fn tool_status(&mut self, branch: &str, call: &str, status: &str) {
        let frame = self.frame().await;
        assert_eq!(frame["method"], "session/update", "{frame}");
        let u = &frame["params"]["update"];
        assert_eq!(u["sessionUpdate"], "tool_call_update", "{frame}");
        assert_eq!(u["toolCallId"], json!([branch, "model", call]).to_string());
        assert_eq!(u["status"], status, "{frame}");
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
                let expected_session = if member.is_some() {
                    json!(["subagent", "session", "child"]).to_string()
                } else {
                    "session".to_owned()
                };
                assert_eq!(p["sessionId"], expected_session);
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
                    assert!(p.get("subject").is_none(), "{p}");
                } else {
                    let subject = &p["subject"];
                    let source = &params["source"];
                    assert_ne!(source["call_id"], id);
                    let tool_id =
                        json!(["main", source["request_id"], source["call_id"]]).to_string();
                    assert_eq!(subject["type"], "tool_call");
                    assert_eq!(subject["toolCall"]["toolCallId"], tool_id);
                    assert_eq!(subject["toolCall"]["rawInput"], params["call"]["input"]);
                    assert_eq!(subject["toolCall"]["name"], params["call"]["name"]);
                }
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
async fn rejected_v1_answers_reopen_only_pending_questions() {
    for outcome in [
        "answered_elsewhere",
        "question_not_pending",
        "operation_interrupted",
        "session_closed",
        "branch_ended",
        "cancelling",
    ] {
        let (mut h, mut c) = client(false, json!({"form":{}})).await;
        c.event("main", turn("turn", 9, None));
        c.event("main", batch(10, json!([ask("ask")])));
        let first = h.interaction(FORM).await;
        h.respond(&first, accepted_form()).await;
        let answer = c.call("session.question.respond").await;
        assert_eq!(answer["params"]["callId"], "ask");
        c.reject(&answer, "connection_busy");
        let retry = h.interaction(FORM).await;
        assert_ne!(retry["id"], first["id"]);
        assert_eq!(retry["params"], first["params"]);
        h.barrier(&mut c, 3).await;
        h.respond(&retry, json!({"action":"decline"})).await;
        let decline = c.call("session.question.respond").await;
        assert_eq!(decline["params"]["callId"], "ask");
        assert_eq!(decline["params"]["declined"], true);
        assert!(decline["params"].get("answers").is_none());
        match outcome {
            "answered_elsewhere" => {
                c.event("main", result(11, "ask"));
                h.barrier(&mut c, 4).await;
                c.reject_answer(&decline, "connection_busy").await;
            }
            "cancelling" => {
                h.cancel().await;
                let stop = c.call("session.stop").await;
                c.reject_answer(&decline, "connection_busy").await;
                h.barrier(&mut c, 4).await;
                c.event("main", result(11, "ask"));
                c.ok(&stop, json!({"stopped":true}));
            }
            code => c.reject_answer(&decline, code).await,
        }
        h.barrier(&mut c, 5).await;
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
    h.tool_status("main", "ask", "pending").await;
    h.tool_status("main", "call", "pending").await;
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
    h.tool_status("main", "call", "completed").await;
    h.respond(&form, accepted_form()).await;
    c.answer("session.question.respond", json!({})).await;
    c.event("main", result(14, "ask"));
    assert_eq!(h.frame().await["params"]["update"]["state"], "running");
    h.tool_status("main", "ask", "completed").await;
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
async fn overlapping_compaction_stops_leave_permissions_and_questions_answerable() {
    let (mut h, mut c) = client(true, json!({"form":{}})).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
    c.event("main", compact_command(9));
    let first = c.call("session.stop").await;
    c.event(
        "main",
        json!({"id":"end","sequence":10,"create_at":1,"type":"context","name":"compaction",
            "data":{"command":9,"through":9,"status":"cancelled","reason":"stopped"}}),
    );
    c.reject(&compact, "compaction_cancelled");
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");

    c.event("main", compact_command(11));
    c.event("main", compacting(12));
    h.state("running").await;
    let mut host = approval("host", "confirm", json!({}));
    host["source"] = json!({"kind":"host","operation_id":"host"});
    c.notice("approval.request", host);
    let permission = h.interaction(PERMISSION).await;
    h.cancel().await;
    let second = c.call("session.stop").await;
    assert_eq!(
        second["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    c.event("main", compacted(13, 12, "cancelled"));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");

    c.event("main", turn("turn", 14, None));
    h.state("running").await;
    c.event("main", batch(15, json!([ask("ask")])));
    assert_eq!(h.state("requires_action").await["background"], json!([]));
    h.tool_status("main", "ask", "pending").await;
    let form = h.frame().await;
    assert_eq!(form["method"], FORM);
    assert_eq!(
        form["params"]["toolCallId"],
        json!(["main", "model", "ask"]).to_string()
    );
    c.reject(&second, "connection_busy");
    c.ok(&first, json!({}));
    assert!(updates_until_list(&mut h, &mut c).await.is_empty());
    h.respond(&permission, selected("reject_once")).await;
    let denial = c.call("approval.respond").await;
    assert_eq!(denial["params"]["requestId"], "approval-host");
    c.ok(&denial, json!({}));
    h.respond(&form, accepted_form()).await;
    let answer = c.call("session.question.respond").await;
    assert_eq!(answer["params"]["callId"], "ask");
    c.ok(&answer, json!({}));
    let mut completed = result(16, "ask");
    completed["data"]["call_event_id"] = json!("step-15");
    c.event("main", completed);
    h.state("running").await;
    h.tool_status("main", "ask", "completed").await;
    c.event("main", turn("turn", 17, Some("done")));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.finish().await;
}

#[tokio::test]
async fn discarding_a_compaction_stop_keeps_the_next_turns_permission_and_question_answerable() {
    let (mut h, mut c) = client(true, json!({"form":{}})).await;
    c.event("main", compacting(9));
    h.state("running").await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    assert!(h.answer(3).await["result"].is_object());
    c.event("main", compacted(10, 9, "completed"));
    assert!(updates_until_list(&mut h, &mut c).await.is_empty());
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());

    c.event("main", turn("turn", 11, None));
    c.event(
        "main",
        batch(
            12,
            json!([ask("ask"),{"id":"call","name":"confirm","input":{}}]),
        ),
    );
    h.tool_status("main", "ask", "pending").await;
    h.tool_status("main", "call", "pending").await;
    let form = h.frame().await;
    assert_eq!(form["method"], FORM);
    c.notice("approval.request", approval("call", "confirm", json!({})));
    let permission = h.frame().await;
    assert_eq!(permission["method"], PERMISSION);
    assert!(updates_until_list(&mut h, &mut c).await.is_empty());

    c.ok(&compact, json!({"status":"completed","sequence":10}));
    h.state("requires_action").await;
    h.respond(&permission, selected("reject_once")).await;
    let denial = c.call("approval.respond").await;
    assert_eq!(denial["params"]["requestId"], "approval-call");
    assert_eq!(denial["params"]["decision"], "deny");
    c.ok(&denial, json!({}));
    c.resolve("approval-call", "deny");
    h.respond(&form, accepted_form()).await;
    let answer = c.call("session.question.respond").await;
    assert_eq!(answer["params"]["callId"], "ask");
    c.ok(&answer, json!({}));
    for (seq, id) in [(13, "call"), (14, "ask")] {
        let mut completed = result(seq, id);
        completed["data"]["call_event_id"] = json!("step-12");
        c.event("main", completed);
    }
    h.tool_status("main", "call", "completed").await;
    h.state("running").await;
    h.tool_status("main", "ask", "completed").await;
    c.event("main", turn("turn", 15, Some("done")));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn cancel_and_close_withdraw_both_requests_before_idle_and_ignore_late_answers() {
    for close in [false, true] {
        let (mut h, mut c, form, permission) = waiting_pair().await;
        if close {
            h.request(3, "session/close", json!({"sessionId":"session"}))
                .await;
            c.close_alone().await;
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
        h.tool_status("main", "ask", if close { "cancelled" } else { "completed" })
            .await;
        h.tool_status("main", "call", "cancelled").await;
        let idle = h.frame().await;
        assert_eq!(idle["params"]["update"]["state"], "idle");
        assert_eq!(idle["params"]["update"]["stopReason"], "cancelled");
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
async fn cancelling_the_visible_turn_only_withdraws_its_foreground_permission() {
    let (mut h, mut c, foreground, _) = waiting_permission().await;
    let mut host = approval("host", "confirm", json!({}));
    host["source"] = json!({"kind":"host","operation_id":"host"});
    c.notice("approval.request", host.clone());
    let background = h.frame().await;
    assert_eq!(background["method"], PERMISSION);
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main","turnId":"turn"})
    );
    h.withdrawn(&foreground).await;
    c.notice("approval.request", approval("late", "confirm", json!({})));
    host["requestId"] = json!("late-host");
    c.notice("approval.request", host);
    let late = h.frame().await;
    assert_eq!(late["method"], PERMISSION);
    assert!(late["params"].get("subject").is_none(), "{late}");
    c.event("main", turn("turn", 11, Some("cancelled")));
    h.tool_status("main", "call", "cancelled").await;
    assert_eq!(
        h.frame().await["params"]["update"]["stopReason"],
        "cancelled"
    );
    c.ok(&stop, json!({"stopped":true,"sequence":11}));
    for (request, id) in [(background, "approval-host"), (late, "late-host")] {
        h.respond(&request, selected("reject_once")).await;
        let answer = c.call("approval.respond").await;
        assert_eq!(answer["params"]["requestId"], id);
        assert_eq!(answer["params"]["decision"], "deny");
        c.ok(&answer, json!({}));
    }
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
async fn rejected_v1_answer_during_failed_load_checks_buffered_results_before_reopening() {
    for (code, settled) in [
        ("connection_busy", false),
        ("service_reloading", false),
        ("connection_busy", true),
    ] {
        let (mut h, mut c) = client(false, json!({"form":{}})).await;
        c.event("main", turn("turn", 9, None));
        c.event("main", batch(10, json!([ask("ask")])));
        let form = h.interaction(FORM).await;
        h.respond(&form, accepted_form()).await;
        let answer = c.call("session.question.respond").await;
        h.request(
            3,
            "session/load",
            json!({"sessionId":"session","cwd":"/tmp","mcpServers":[]}),
        )
        .await;
        let attach = c.call("session.attach").await;
        c.reject_answer(&answer, code).await;
        if settled {
            c.event("main", batch(11, json!([])));
            c.event("main", result(12, "ask"));
        }
        h.barrier(&mut c, 4).await;
        c.reject(&attach, "connection_busy");
        assert_eq!(
            h.answer(3).await["error"]["data"]["nativeAppError"],
            "connection_busy"
        );
        if !settled {
            let retry = h.interaction(FORM).await;
            assert_ne!(retry["id"], form["id"]);
            assert_eq!(retry["params"], form["params"]);
        }
        h.barrier(&mut c, 5).await;
        h.finish().await;
    }
}

fn file_approval() -> Value {
    let mut file = approval("file", "read", json!({"path":"/outside/item"}));
    file["grant"] = json!({"path":"/outside/item","kind":"file","mode":"read"});
    file
}

fn assert_once_options(request: &Value) {
    assert_eq!(
        request["params"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["optionId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["allow_once", "reject_once"]
    );
}

#[tokio::test]
async fn v1_completing_and_stopping_other_turns_keep_both_requests_answerable() {
    let (mut h, mut c) = client(false, json!({"form":{}})).await;
    c.event("main", batch(10, json!([ask("ask")])));
    let form = h.interaction(FORM).await;
    let mut approval = file_approval();
    approval.as_object_mut().unwrap().remove("source");
    c.notice("approval.request", approval);
    let permission = h.interaction(PERMISSION).await;

    c.event("main", turn("first", 11, None));
    c.event("main", turn("first", 12, Some("end_turn")));
    h.barrier(&mut c, 3).await;

    h.unkeyed(4, "second").await;
    let submit = timeout_at(c.deadline, c.native.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(submit["method"], "session.submit");
    let event = input(&submit, "message", 13);
    c.ok(&submit, json!({"event":event}));
    c.event("main", event);
    c.event("main", terminal("message", 14, "applied"));
    c.event("main", turn("second", 15, None));
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    c.answer("session.stop", json!({"sequence":16})).await;
    assert_eq!(h.answer(4).await["result"]["stopReason"], "cancelled");
    c.event("main", turn("second", 16, Some("cancelled")));
    h.barrier(&mut c, 6).await;

    h.respond(&form, accepted_form()).await;
    let answer = c.call("session.question.respond").await;
    assert_eq!(answer["params"]["callId"], "ask");
    c.ok(&answer, json!({}));
    c.event("main", result(17, "ask"));
    h.respond(&permission, selected("reject_once")).await;
    let deny = c.call("approval.respond").await;
    assert_eq!(deny["params"]["requestId"], "approval-file");
    assert_eq!(deny["params"]["decision"], "deny");
    c.ok(&deny, json!({}));
    c.resolve("approval-file", "deny");
    h.finish().await;
}

#[tokio::test]
async fn rejected_v1_grant_during_cancellation_follows_the_turn_not_the_queued_message() {
    for outcome in [
        "failed_stop",
        "withdrawn",
        "stopped",
        "stop_before_turn_end",
    ] {
        let (mut h, mut c) = client(false, json!({})).await;
        let starting = outcome == "stop_before_turn_end";
        if !starting {
            c.event("main", turn("turn", 9, None));
        }
        h.unkeyed(3, "message").await;
        let submit = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(submit["method"], "session.submit");
        let event = input(&submit, "message", if starting { 9 } else { 10 });
        c.ok(&submit, json!({"event":event}));
        c.event("main", event);
        if starting {
            c.event("main", terminal("message", 10, "applied"));
            c.event("main", turn("turn", 11, None));
        } else if outcome != "withdrawn" {
            c.event("main", terminal("message", 11, "consumed"));
        }
        c.notice("approval.request", file_approval());
        let request = h.interaction(PERMISSION).await;
        h.respond(&request, selected("allow_session")).await;
        let answer = c.call("approval.respond").await;
        assert_eq!(answer["params"]["grantScope"], "session");
        h.cancel().await;
        let cancel = if outcome == "withdrawn" {
            let call = c.call("session.input.withdraw").await;
            assert_eq!(call["params"]["inputId"], "message");
            call
        } else {
            c.call("session.stop").await
        };
        c.reject_answer(&answer, "connection_busy").await;
        h.barrier(&mut c, 4).await;
        if matches!(outcome, "stopped" | "stop_before_turn_end") {
            c.notice(
                "approval.cancelled",
                json!({"sessionId":"session","branchId":"main","requestId":"approval-file"}),
            );
        }
        match outcome {
            "withdrawn" => c.ok(&cancel, json!({"status":"deleted"})),
            "failed_stop" => c.reject(&cancel, "connection_busy"),
            "stop_before_turn_end" => c.ok(&cancel, json!({"sequence":12})),
            _ => {
                c.event("main", turn("turn", 12, Some("cancelled")));
                c.ok(&cancel, json!({"sequence":12}));
            }
        }
        assert_eq!(h.answer(3).await["result"]["stopReason"], "cancelled");
        if matches!(outcome, "failed_stop" | "withdrawn") {
            let retry = h.interaction(PERMISSION).await;
            assert_ne!(retry["id"], request["id"]);
            assert_once_options(&retry);
            h.respond(&retry, selected("reject_once")).await;
            let deny = c.call("approval.respond").await;
            assert_eq!(deny["params"]["decision"], "deny");
            assert!(deny["params"].get("grantScope").is_none());
            c.ok(&deny, json!({}));
        }
        h.barrier(&mut c, 5).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn rejected_cleanup_for_an_ended_member_does_not_repeat_the_denial() {
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2, json!({})).await;
        let member = approval(
            "call",
            "member_approval_allow",
            json!({"approvalId":"route"}),
        );
        c.notice("approval.request", member);
        c.answer(DETAIL, json!({"state":"ended"})).await;
        let answer = c.call("approval.respond").await;
        assert_eq!(answer["params"]["decision"], "deny");
        c.reject_answer(&answer, "connection_busy").await;
        h.barrier(&mut c, 3).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn rejected_approval_answers_require_a_fresh_choice_until_resolved() {
    for v2 in [false, true] {
        for choice in ["allow_once", "reject_once", "allow_session"] {
            let (mut h, mut c) = client(v2, json!({})).await;
            c.notice("approval.request", file_approval());
            let mut request = h.interaction(PERMISSION).await;
            for (id, option, code) in [
                (3, choice, "connection_busy"),
                (4, "reject_once", "connection_busy"),
                (5, "allow_once", "service_reloading"),
            ] {
                h.respond(&request, selected(option)).await;
                let answer = c.call("approval.respond").await;
                assert_eq!(answer["params"]["requestId"], "approval-file");
                let decision = if option == "reject_once" {
                    "deny"
                } else {
                    "allow"
                };
                assert_eq!(answer["params"]["decision"], decision);
                if option == "allow_session" {
                    assert_eq!(answer["params"]["grantScope"], "session");
                } else {
                    assert!(answer["params"].get("grantScope").is_none());
                }
                c.reject(&answer, code);
                let retry = h.interaction(PERMISSION).await;
                assert_ne!(retry["id"], request["id"]);
                assert_once_options(&retry);
                h.barrier(&mut c, id).await;
                request = retry;
            }
            h.respond(&request, selected("allow_once")).await;
            let answer = c.call("approval.respond").await;
            assert_eq!(answer["params"]["decision"], "allow");
            assert!(answer["params"].get("grantScope").is_none());
            c.resolve("approval-file", "deny");
            h.barrier(&mut c, 6).await;
            c.reject_answer(&answer, "connection_busy").await;
            h.barrier(&mut c, 7).await;
            h.finish().await;
        }
    }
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

async fn withdrawn_pair(h: &mut Harness, form: &Value, permission: &Value) {
    let mut withdrawn = Vec::new();
    for _ in 0..2 {
        let f = h.frame().await;
        assert_eq!(f["method"], "$/cancel_request");
        withdrawn.push(f["params"]["requestId"].clone());
    }
    assert!(withdrawn.contains(&form["id"]));
    assert!(withdrawn.contains(&permission["id"]));
}

#[tokio::test]
async fn failed_close_reissues_only_the_requests_still_pending_on_the_server() {
    let (mut h, mut c, form, permission) = waiting_pair().await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    let close = c.call("session.list").await;
    withdrawn_pair(&mut h, &form, &permission).await;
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
    h.tool_status("main", "call", "completed").await;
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

async fn active_history(c: &mut Controls, events: Vec<Value>, resume: bool) {
    let through = events.last().unwrap()["sequence"].as_u64().unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":through,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    let read = c.call("session.history").await;
    let after = if resume { 0 } else { 10 };
    assert_eq!(read["params"]["after"], after);
    let events: Vec<_> = events
        .into_iter()
        .filter(|e| e["sequence"].as_u64().unwrap() > after)
        .collect();
    c.ok(&read, page(through, json!(events)));
    if resume {
        c.directory("main").await;
    }
}

async fn active_turn(c: &mut Controls, through: u64) {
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
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp","replayFrom":{"type":"start"}}),
    )
    .await;
    let mut stale = batch(6, json!([{"id":"old","name":"confirm","input":{}}]));
    stale["data"]["turn_id"] = json!("before");
    let calls = ["finished", "completed", "busy", "call"]
        .map(|id| json!({"id":id,"name":"confirm","input":{}}));
    let completed = step(
        12,
        "tool-completed",
        json!({"call_id":"completed",
        "call_event_id":"step-10","result":{"content":"done"}}),
    );
    active_history(
        &mut c,
        vec![
            stale,
            turn("before", 8, Some("done")),
            turn("turn", 9, None),
            batch(10, json!(calls)),
            result(11, "finished"),
            completed,
        ],
        true,
    )
    .await;
    for (id, status) in [
        ("old", "cancelled"),
        ("finished", "completed"),
        ("busy", "pending"),
        ("call", "pending"),
        ("completed", "in_progress"),
    ] {
        h.tool_status("main", id, status).await;
    }
    assert_eq!(
        h.frame().await["params"]["update"]["sessionUpdate"],
        "replay_complete"
    );
    h.state("running").await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], 2);
    assert!(reply["result"].is_object() && reply["result"].get("sessionId").is_none());
    c.notice("approval.request", approval("call", "confirm", json!({})));
    let permission = h.frame().await;
    assert_eq!(permission["params"]["sessionId"], "session");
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
        mark_history_end("session");
        active_history(&mut c, events, false).await;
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
            if history_complete(&frame) {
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

async fn waiting_permission() -> (Harness, Controls, Value, Vec<Value>) {
    let (mut h, c) = client(true, json!({"form":{}})).await;
    let events = vec![
        turn("turn", 9, None),
        batch(10, json!([{"id":"call","name":"confirm","input":{}}])),
    ];
    for event in &events {
        c.event("main", event.clone());
    }
    h.state("running").await;
    c.notice("approval.request", approval("call", "confirm", json!({})));
    let request = h.blocked(PERMISSION).await;
    (h, c, request, events)
}

async fn updates_until_list(h: &mut Harness, c: &mut Controls) -> Vec<String> {
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let mut seen = Vec::new();
    loop {
        let f = h.frame().await;
        if f["id"] == 4 {
            return seen;
        }
        assert_eq!(f["method"], "session/update", "{f}");
        let u = &f["params"]["update"];
        if let Some(v) = u["state"].as_str().or(u["content"]["text"].as_str()) {
            seen.push(v.to_owned());
        }
    }
}

#[tokio::test]
async fn reconnect_does_not_publish_a_wait_for_an_approval_already_settled_in_replay() {
    let (mut h, mut c, request, mut events) = waiting_permission().await;
    c.frames.send(json!("fixture")).unwrap();
    h.withdrawn(&request).await;
    c.answer(
        "session.attach",
        json!({"sequence":11,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.notice("approval.request", approval("call", "confirm", json!({})));
    c.directory("main").await;
    let query = c.call("session.history").await;
    let mut next = step(14, "model-start", json!({}));
    next["data"]["request_id"] = json!("next");
    let mut chunk = step(15, "text", json!({"delta":"progress"}));
    chunk["data"]["request_id"] = json!("next");
    c.resolve("approval-call", "allow");
    for e in [result(13, "call"), next, chunk] {
        c.event("main", e.clone());
        events.push(e);
    }
    assert_eq!(query["params"]["after"], 10);
    c.ok(&query, page(15, json!(&events[2..])));

    h.state("running").await;
    let seen = updates_until_list(&mut h, &mut c).await;
    h.finish().await;
    assert_eq!(seen, ["progress"]);
}

#[tokio::test]
async fn a_late_grant_cannot_resume_a_cancelling_closing_or_deleted_session() {
    for op in ["session/cancel", "session/close", "session/delete"] {
        let (mut h, mut c, request, _) = waiting_permission().await;
        let call = if op == "session/cancel" {
            h.cancel().await;
            c.call("session.stop").await
        } else {
            h.request(3, op, json!({"sessionId":"session"})).await;
            if op == "session/close" {
                c.directory("main").await;
                c.clients(1).await;
                c.clients(1).await;
                c.call("session.stop").await
            } else {
                c.call("session.delete").await
            }
        };
        h.withdrawn(&request).await;
        c.resolve("approval-call", "allow");
        c.event("main", result(13, "call"));
        c.event("main", turn("turn", 14, Some("cancelled")));
        c.ok(&call, json!({}));
        if op == "session/close" {
            c.answer("session.idle", json!({})).await;
            c.answer("session.idle", json!({})).await;
            assert_eq!(c.next_method().await, "session.detach");
        } else if op == "session/delete" {
            c.notice("session.closed", json!({"sessionId":"session"}));
        }
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        if op != "session/cancel" {
            assert_eq!(h.frame().await["id"], 3);
        }
        c.resolve("approval-call", "allow");
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn a_new_question_can_block_after_an_approved_tool_finishes() {
    let (mut h, mut c, request, _) = waiting_permission().await;
    c.resolve("approval-call", "allow");
    h.withdrawn(&request).await;
    h.state("running").await;
    c.event("main", result(13, "call"));
    let mut question = batch(14, json!([ask("next")]));
    question["data"]["request_id"] = json!("next");
    c.event("main", question);
    let form = h.blocked(FORM).await;
    c.event("main", turn("turn", 15, Some("cancelled")));
    h.withdrawn(&form).await;
    h.state("idle").await;
    assert!(updates_until_list(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn reconnect_uses_tool_results_from_earlier_pages_before_reporting_a_new_wait() {
    let (mut h, mut c, first, _) = waiting_permission().await;
    c.resolve("approval-call", "allow");
    h.withdrawn(&first).await;
    h.state("running").await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":80,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    let mut second = approval("second", "confirm", json!({}));
    second["source"]["request_id"] = json!("next");
    c.notice("approval.request", second);
    c.directory("main").await;
    let mut calls = batch(80, json!([{"id":"second","name":"confirm","input":{}}]));
    calls["data"]["request_id"] = json!("next");
    let mut events: Vec<_> = (17..80)
        .map(|i| {
            let mut e = step(i, "text", json!({"delta":"x"}));
            e["data"]["request_id"] = json!("next");
            e
        })
        .collect();
    events.push(calls);
    let query = c.call("session.history").await;
    assert_eq!(query["params"]["after"], 10);
    assert!(query["params"].get("through").is_none());
    c.ok(
        &query,
        json!({"through":80,"nextAfter":13,"done":false,"events":[result(13,"call")]}),
    );
    let query = c.call("session.history").await;
    assert_eq!(query["params"]["after"], 13);
    assert_eq!(query["params"]["through"], 80);
    let mut next = step(16, "model-start", json!({}));
    next["data"]["request_id"] = json!("next");
    c.ok(
        &query,
        json!({"through":80,"nextAfter":16,"done":false,"events":[next]}),
    );
    let query = c.call("session.history").await;
    assert_eq!(query["params"]["after"], 16);
    assert_eq!(query["params"]["through"], 80);
    c.ok(&query, page(80, json!(events)));
    let mut states = Vec::new();
    loop {
        let f = h.frame().await;
        if f["method"] == PERMISSION {
            break;
        }
        if let Some(v) = f["params"]["update"]["state"].as_str() {
            states.push(v.to_owned());
        }
    }
    states.extend(updates_until_list(&mut h, &mut c).await);
    h.finish().await;
    assert_eq!(states, ["requires_action"]);
}

#[tokio::test]
async fn reconnect_only_keeps_waiting_for_a_reissued_permission() {
    for (reissued, progress) in [(true, false), (false, false), (false, true)] {
        let (mut h, mut c) = client(true, json!({})).await;
        let start = turn("turn", 9, None);
        c.event("main", start.clone());
        h.state("running").await;
        let external = approval("external", "confirm", json!({}));
        c.notice("approval.request", external.clone());
        let first = h.blocked(PERMISSION).await;
        c.frames.send(json!("fixture")).unwrap();
        h.withdrawn(&first).await;
        c.answer(
            "session.attach",
            json!({"sequence":9,"model":{"providerId":"test","modelId":"model"}}),
        )
        .await;
        if reissued {
            c.notice("approval.request", external);
        }
        if progress {
            c.notice(
                "session.model.progress",
                json!({"sessionId":"session","branchId":"main","turnId":"turn",
                    "requestId":"next","text":"streaming","textOffset":0,
                    "thinking":"","thinkingOffset":0}),
            );
        }
        c.directory("main").await;
        let read = c.call("session.history").await;
        assert_eq!(read["params"]["after"], 9);
        if !reissued {
            mark_history_end("session");
        }
        c.ok(&read, page(9, json!([])));

        loop {
            let frame = h.frame().await;
            assert!(frame["params"]["update"]["state"].is_null(), "{frame}");
            if frame["method"] == PERMISSION {
                assert!(reissued);
                assert_ne!(first["id"], frame["id"]);
                break;
            }
            if !reissued && history_complete(&frame) {
                break;
            }
        }
        let states = updates_until_list(&mut h, &mut c).await;
        if reissued {
            assert!(states.is_empty(), "{states:?}");
        } else if progress {
            assert_eq!(states, ["running", "streaming"]);
        } else {
            assert_eq!(states, ["running"]);
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn replay_withdraws_settled_permissions_before_the_marker_and_discards_held_requests() {
    for method in ["approval.resolved", "approval.cancelled"] {
        let (mut h, mut c, request, events) = waiting_permission().await;
        let read = resume::begin(&mut h, &mut c, 3).await;
        c.notice("approval.request", approval("held", "confirm", json!({})));
        for id in ["approval-call", "approval-held"] {
            c.notice(
                method,
                json!({"sessionId":"session","branchId":"main","requestId":id,"decision":"allow"}),
            );
        }
        h.withdrawn(&request).await;
        c.ok(&read, page(10, json!(events)));
        c.directory("main").await;
        h.tool_status("main", "call", "pending").await;
        assert_eq!(
            h.frame().await["params"]["update"]["sessionUpdate"],
            "replay_complete"
        );
        h.state("running").await;
        assert_eq!(h.frame().await["id"], 3);
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn resume_reports_a_blocked_turn_before_replying_and_replay_precedes_the_permission() {
    for replay in [false, true] {
        let (mut h, mut c) = start_with(Daemon::Script, true, 64 * 1024, String::new()).await;
        h.initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
        )
        .await;
        let read = if replay {
            resume::begin(&mut h, &mut c, 2).await
        } else {
            h.request(
                2,
                "session/resume",
                json!({"sessionId":"session","cwd":"/tmp"}),
            )
            .await;
            c.answer("session.attach", json!({"sequence":10})).await;
            c.directory("main").await;
            active_turn(&mut c, 10).await;
            c.call("session.history").await
        };
        c.notice("approval.request", approval("call", "confirm", json!({})));
        let mut events = Vec::new();
        if replay {
            events.push(turn("turn", 9, None));
        }
        events.push(batch(
            10,
            json!([{"id":"call","name":"confirm","input":{}}]),
        ));
        c.ok(&read, page(10, json!(events)));
        c.directory("main").await;
        h.tool_status("main", "call", "pending").await;
        if replay {
            assert_eq!(
                h.frame().await["params"]["update"]["sessionUpdate"],
                "replay_complete"
            );
        }
        h.state("requires_action").await;
        assert_eq!(h.frame().await["id"], 2);
        let request = h.frame().await;
        assert_eq!(request["method"], PERMISSION);
        h.respond(&request, selected("allow_once")).await;
        let answer = c.call("approval.respond").await;
        assert_eq!(answer["params"]["decision"], "allow");
        c.ok(&answer, json!({}));
        c.resolve("approval-call", "allow");
        h.state("running").await;
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn v1_questions_remain_answerable_when_session_deletion_fails() {
    let (mut h, mut c) = client(false, json!({"form":{}})).await;
    c.event("main", turn("turn", 9, None));
    h.request(3, "session/delete", json!({"sessionId":"session"}))
        .await;
    let delete = c.call("session.delete").await;
    c.event("main", batch(10, json!([ask("ask")])));
    c.reject(&delete, "connection_busy");
    let mut error = false;
    let mut form = None;
    while !error || form.is_none() {
        let f = h.frame().await;
        match f["method"].as_str() {
            Some("session/update") => {}
            Some(FORM) => assert!(form.replace(f).is_none()),
            None if f["id"] == 3 => {
                assert!(f["error"].is_object());
                error = true;
            }
            _ => panic!("unexpected frame during delete: {f}"),
        }
    }
    h.respond(&form.unwrap(), accepted_form()).await;
    let answer = c.call("session.question.respond").await;
    assert_eq!(answer["params"]["callId"], "ask");
    c.ok(&answer, json!({}));
    h.finish().await;
}

async fn reissued_pair(h: &mut Harness, form: &Value, permission: &Value) -> (Value, Value) {
    let warning = h.frame().await;
    let update = &warning["params"]["update"];
    assert_eq!(update["sessionUpdate"], "notice", "{warning}");
    assert_eq!(update["severity"], "warning");
    assert!(update["title"].as_str().unwrap().contains("confirm"));
    let first = h.frame().await;
    let second = h.frame().await;
    let (question, retry) = if first["method"] == FORM {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(question["method"], FORM);
    assert_eq!(retry["method"], PERMISSION);
    assert_ne!(question["id"], form["id"]);
    assert_ne!(retry["id"], permission["id"]);
    (question, retry)
}

#[tokio::test]
async fn a_failed_stop_reopens_both_pending_requests_and_resume_does_not_duplicate_them() {
    let (mut h, mut c, form, permission) = waiting_pair().await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    withdrawn_pair(&mut h, &form, &permission).await;
    c.reject(&stop, "connection_busy");
    let (question, retry) = reissued_pair(&mut h, &form, &permission).await;
    h.request(
        6,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":10,"origin":"acp"}))
        .await;
    c.notice("approval.request", approval("call", "confirm", json!({})));
    c.directory("main").await;
    h.state("requires_action").await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], 6, "{reply}");
    assert!(reply["result"].is_object());
    h.respond(&permission, selected("allow_once")).await;
    h.respond(&form, accepted_form()).await;
    h.respond(&retry, selected("reject_once")).await;
    let denial = c.call("approval.respond").await;
    assert_eq!(denial["params"]["decision"], "deny");
    c.ok(&denial, json!({}));
    c.resolve("approval-call", "deny");
    c.event("main", result(11, "call"));
    h.respond(&question, accepted_form()).await;
    c.answer("session.question.respond", json!({})).await;
    c.event("main", result(12, "ask"));
    h.state("running").await;
    assert!(updates_until_list(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn stopped_false_does_not_reopen_a_withdrawn_permission() {
    let (mut h, mut c, request, _) = waiting_permission().await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    h.withdrawn(&request).await;
    c.ok(&stop, json!({"stopped":false}));
    assert!(updates_until_list(&mut h, &mut c).await.is_empty());
    c.event("main", turn("turn", 11, Some("done")));
    h.state("idle").await;
    h.finish().await;
}

#[tokio::test]
async fn disconnect_during_stop_reissues_permission_only_once_on_reconnect() {
    let (mut h, mut c, request, _) = waiting_permission().await;
    h.cancel().await;
    c.call("session.stop").await;
    h.withdrawn(&request).await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer("session.attach", json!({"sequence":10,"origin":"acp"}))
        .await;
    c.notice("approval.request", approval("call", "confirm", json!({})));
    c.directory("main").await;
    c.answer("session.history", page(10, json!([]))).await;
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["turnId"], "turn");
    c.reject(&stop, "service_reloading");
    let retry = h.interaction(PERMISSION).await;
    assert_ne!(retry["id"], request["id"]);
    h.respond(&retry, selected("reject_once")).await;
    let answer = c.call("approval.respond").await;
    assert_eq!(answer["params"]["decision"], "deny");
    c.ok(&answer, json!({}));
    updates_until_list(&mut h, &mut c).await;
    h.finish().await;
}

async fn cancel_during_switch() -> (Harness, Controls, Value, Value) {
    let (mut h, mut c) = client(true, json!({"form":{}})).await;
    c.event("main", resume::changed("child", 9));
    let snapshot = c.call("session.turn.get").await;
    assert_eq!(snapshot["params"]["branchId"], "child");
    c.event("child", turn("turn", 1, None));
    c.event(
        "child",
        batch(
            2,
            json!([{"id":"a","name":"confirm","input":{}},{"id":"b","name":"confirm","input":{}}]),
        ),
    );
    let mut first = approval("a", "confirm", json!({}));
    first["branchId"] = json!("child");
    c.notice("approval.request", first);
    let shown = h.interaction(PERMISSION).await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"child","turnId":"turn"})
    );
    h.withdrawn(&shown).await;
    (h, c, snapshot, stop)
}

#[tokio::test]
async fn cancel_during_a_switch_withdraws_and_suppresses_the_destination_turn_permissions() {
    let (mut h, mut c, _, stop) = cancel_during_switch().await;
    let mut second = approval("b", "confirm", json!({}));
    second["branchId"] = json!("child");
    c.notice("approval.request", second);
    assert!(updates_until_list(&mut h, &mut c).await.is_empty());
    c.ok(&stop, json!({"stopped":true,"sequence":3}));
    h.finish().await;
}

#[tokio::test]
async fn a_second_switch_keeps_the_stopped_turns_late_requests_hidden() {
    let (mut h, mut c, first, stop) = cancel_during_switch().await;
    c.event("main", resume::changed("main", 10));
    let second = c.call("session.turn.get").await;
    assert_eq!(second["params"]["branchId"], "main");
    let mut late = approval("b", "confirm", json!({}));
    late["branchId"] = json!("child");
    c.notice("approval.request", late);
    let mut question = batch(3, json!([ask("late")]));
    question["data"]["request_id"] = json!("late");
    c.event("child", question);
    let mut host = approval("host", "confirm", json!({}));
    host["branchId"] = json!("child");
    host["source"] = json!({"kind":"host","operation_id":"op"});
    c.notice("approval.request", host);
    let next = h.interaction(PERMISSION).await;
    assert!(next["params"].get("subject").is_none(), "{next}");
    assert!(updates_until_list(&mut h, &mut c).await.is_empty());
    c.ok(&first, json!({"branchId":"child","through":0,"turn":null}));
    c.ok(&second, json!({"branchId":"main","through":10,"turn":null}));
    c.ok(&stop, json!({"stopped":true,"sequence":5}));
    h.finish().await;
}

async fn switch_while_stopping() -> (Harness, Controls, Value, Value, Value) {
    let (mut h, mut c, form, permission) = waiting_pair().await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main","turnId":"turn"})
    );
    withdrawn_pair(&mut h, &form, &permission).await;
    c.event("main", resume::changed("child", 11));
    c.switched("child").await;
    h.state("idle").await;
    resume::reload_warning(&mut h).await;
    (h, c, stop, form, permission)
}

#[tokio::test]
async fn a_failed_stop_reopens_pending_requests_on_the_previous_branch() {
    let (mut h, mut c, stop, form, permission) = switch_while_stopping().await;
    c.reject(&stop, "connection_busy");
    let (question, retry) = reissued_pair(&mut h, &form, &permission).await;
    h.request(
        5,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":11,"origin":"acp"}))
        .await;
    c.notice("approval.request", approval("call", "confirm", json!({})));
    c.directory("child").await;
    h.state("idle").await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], 5, "{reply}");
    assert!(reply["result"].is_object());
    h.respond(&retry, selected("reject_once")).await;
    let answer = c.call("approval.respond").await;
    assert_eq!(answer["params"]["branchId"], "main");
    assert_eq!(answer["params"]["decision"], "deny");
    c.ok(&answer, json!({}));
    h.respond(&question, accepted_form()).await;
    let answer = c.call("session.question.respond").await;
    assert_eq!(answer["params"]["branchId"], "main");
    c.ok(&answer, json!({}));
    assert!(updates_until_list(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn a_late_stop_error_leaves_settled_requests_on_the_previous_branch_closed() {
    for cancelled in [false, true] {
        let (mut h, mut c, stop, _, _) = switch_while_stopping().await;
        if cancelled {
            c.notice(
                "approval.cancelled",
                json!({"sessionId":"session","branchId":"main",
                "requestId":"approval-call","reason":"cancelled"}),
            );
        } else {
            c.resolve("approval-call", "deny");
        }
        c.event("main", result(12, "ask"));
        c.event("main", result(13, "call"));
        c.event("main", turn("turn", 14, Some("cancelled")));
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        c.reject(&stop, "connection_busy");
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        h.unkeyed(6, "next").await;
        h.changed(6).await;
        h.reload(&mut c, "child", 8).await;
        h.unkeyed(6, "next").await;
        let submit = c.call("session.submit").await;
        assert_eq!(submit["params"]["branchId"], "child");
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn a_stop_reply_keeps_the_stopped_turns_late_question_hidden() {
    for reply in [
        json!({"stopped":true,"sequence":12}),
        json!({"stopped":false}),
    ] {
        let (mut h, mut c, permission, _) = waiting_permission().await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        h.withdrawn(&permission).await;
        c.event("main", batch(11, json!([ask("late")])));
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        c.ok(&stop, reply);
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        c.event("main", turn("turn", 12, Some("cancelled")));
        h.state("idle").await;
        h.finish().await;
    }
}

async fn next_turn_before_stop_reply() -> (Harness, Controls, Value) {
    let (mut h, mut c, permission, _) = waiting_permission().await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    h.withdrawn(&permission).await;
    c.resolve("approval-call", "deny");
    c.event("main", result(11, "call"));
    c.event("main", turn("turn", 12, Some("cancelled")));
    h.state("idle").await;
    c.event("main", turn("new", 13, None));
    h.state("running").await;
    (h, c, stop)
}

#[tokio::test]
async fn a_late_stop_reply_releases_the_next_turns_question_once() {
    for reply in [
        Some(json!({"stopped":true,"sequence":12})),
        Some(json!({"stopped":false})),
        None,
    ] {
        let (mut h, mut c, stop) = next_turn_before_stop_reply().await;
        let mut calls = batch(14, json!([ask("next")]));
        calls["data"]["turn_id"] = json!("new");
        calls["data"]["request_id"] = json!("new-model");
        c.event("main", calls);
        h.state("requires_action").await;
        let tool = h.frame().await;
        let update = &tool["params"]["update"];
        assert_eq!(update["sessionUpdate"], "tool_call_update");
        assert_eq!(update["status"], "pending");
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        if let Some(reply) = reply {
            c.ok(&stop, reply);
        } else {
            c.reject(&stop, "connection_busy");
        }
        let form = h.interaction(FORM).await;
        assert_eq!(
            form["params"]["toolCallId"],
            json!(["main", "new-model", "next"]).to_string()
        );
        assert_eq!(form["params"]["toolCallId"], update["toolCallId"]);
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        h.respond(&form, accepted_form()).await;
        let answer = c.call("session.question.respond").await;
        assert_eq!(answer["params"]["callId"], "next");
        c.ok(&answer, json!({}));
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn a_late_stop_reply_leaves_the_next_turns_permission_answerable() {
    for success in [false, true] {
        let (mut h, mut c, stop) = next_turn_before_stop_reply().await;
        let mut calls = batch(14, json!([{"id":"next","name":"confirm","input":{}}]));
        calls["data"]["turn_id"] = json!("new");
        calls["data"]["request_id"] = json!("new-model");
        c.event("main", calls);
        let mut next = approval("next", "confirm", json!({}));
        next["source"]["turn_id"] = json!("new");
        next["source"]["request_id"] = json!("new-model");
        c.notice("approval.request", next);
        let shown = h.blocked(PERMISSION).await;
        if success {
            c.ok(&stop, json!({"stopped":true,"sequence":12}));
        } else {
            c.reject(&stop, "connection_busy");
        }
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        h.respond(&shown, selected("reject_once")).await;
        let answer = c.call("approval.respond").await;
        assert_eq!(answer["params"]["requestId"], "approval-next");
        assert_eq!(answer["params"]["decision"], "deny");
        c.ok(&answer, json!({}));
        h.finish().await;
    }
}

#[tokio::test]
async fn a_permission_on_another_branch_gets_one_outcome_for_its_subject() {
    for (choice, decision, status) in [
        ("allow_once", "allow", "completed"),
        ("reject_once", "deny", "failed"),
    ] {
        let (mut h, mut c) = client(true, json!({})).await;
        let mut request = approval("call", "confirm", json!({}));
        request["branchId"] = json!("other");
        c.notice("approval.request", request);
        let shown = h.frame().await;
        assert_eq!(shown["method"], PERMISSION);
        assert_eq!(
            shown["params"]["subject"]["toolCall"]["toolCallId"],
            json!(["other", "model", "call"]).to_string()
        );
        h.respond(&shown, selected(choice)).await;
        let reply = c.call("approval.respond").await;
        assert_eq!(reply["params"]["decision"], decision);
        c.ok(&reply, json!({}));
        c.resolve_on("other", "approval-call", decision);
        let mut end = result(12, "call");
        end["data"]["results"][0]["result"]["isError"] = json!(decision == "deny");
        c.event("other", end.clone());
        h.tool_status("other", "call", status).await;
        c.event("other", end);
        c.event("other", turn("turn", 13, Some("done")));
        h.request(3, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 3);
        h.finish().await;
    }
}

#[tokio::test]
async fn file_changes_follow_a_write_permission_on_another_branch() {
    let (mut h, mut c) = client(true, json!({})).await;
    let mut request = approval("call", "write", json!({}));
    request["branchId"] = json!("other");
    c.notice("approval.request", request);
    let shown = h.frame().await;
    assert_eq!(shown["method"], PERMISSION);
    h.respond(&shown, selected("allow_once")).await;
    c.answer("approval.respond", json!({})).await;
    c.resolve_on("other", "approval-call", "allow");
    let mut end = result(12, "call");
    end["data"]["results"][0]["result"]["structuredContent"] =
        json!({"fileChange":{"path":"/file","operation":"add"}});
    c.event("other", end);
    let done = &h.frame().await["params"]["update"];
    assert_eq!(
        done["toolCallId"],
        shown["params"]["subject"]["toolCall"]["toolCallId"]
    );
    assert_eq!(done["status"], "completed");
    assert_eq!(done["content"][0]["content"]["text"], "done");
    assert_eq!(
        done["content"][1]["changes"],
        json!([{"path":"/file","operation":"add"}])
    );
    h.finish().await;
}

#[tokio::test]
async fn a_permission_before_the_switch_snapshot_joins_the_same_tool_afterwards() {
    let (mut h, mut c) = client(true, json!({})).await;
    c.event(
        "main",
        json!({"id":"change","sequence":9,"create_at":1,"type":"branch","name":"default",
        "data":{"branch":"child","source":{"kind":"user","operation_id":"op"}}}),
    );
    let read = c.call("session.turn.get").await;
    let call = batch(2, json!([{"id":"call","name":"confirm","input":{}}]));
    c.event("child", call.clone());
    let mut request = approval("call", "confirm", json!({}));
    request["branchId"] = json!("child");
    c.notice("approval.request", request);
    let shown = h.frame().await;
    assert_eq!(shown["method"], PERMISSION);
    assert_eq!(
        shown["params"]["subject"]["toolCall"]["toolCallId"],
        json!(["child", "model", "call"]).to_string()
    );
    c.ok(
        &read,
        json!({"branchId":"child","through":2,"turn":{"sequence":1,"turnId":"turn","ended":false}}),
    );
    c.answer("session.history", page(2, json!([call]))).await;
    c.directory("child").await;
    h.tool_status("child", "call", "pending").await;
    h.state("requires_action").await;
    h.respond(&shown, selected("allow_once")).await;
    c.answer("approval.respond", json!({})).await;
    c.resolve_on("child", "approval-call", "allow");
    h.state("running").await;
    c.event("child", result(3, "call"));
    h.tool_status("child", "call", "completed").await;
    c.event("child", turn("turn", 4, Some("done")));
    assert_eq!(h.frame().await["params"]["update"]["state"], "idle");
    h.finish().await;
}

#[tokio::test]
async fn interrupted_replay_withdraws_the_form_before_releasing_a_held_result() {
    for close in [true, false] {
        let (mut h, mut c, form, permission) = waiting_pair().await;
        c.resolve("approval-call", "allow");
        h.withdrawn(&permission).await;
        h.state("running").await;
        let _history = resume::begin(&mut h, &mut c, 3).await;
        c.event("main", result(11, "call"));
        if close {
            c.notice("session.closed", json!({"sessionId":"session"}));
        } else {
            c.frames.send(json!("fixture")).unwrap();
        }
        let error = h.frame().await;
        assert_eq!(error["id"], 3, "{error}");
        assert!(error["error"].is_object());
        h.withdrawn(&form).await;
        h.tool_status("main", "call", "completed").await;
        if close {
            h.tool_status("main", "ask", "cancelled").await;
            assert_eq!(h.frame().await["params"]["update"]["state"], "idle");
        } else {
            assert_eq!(c.next_method().await, "reconnected");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn recovery_other_branch_resolves_before_permission_is_sent() {
    let (mut h, mut c) = client(true, json!({})).await;
    c.event("other", turn("turn", 9, None));
    c.event(
        "other",
        batch(
            10,
            json!([{
                "id":"call","name":"member_approval_allow","input":{"approvalId":"route"}
            }]),
        ),
    );
    let mut request = approval(
        "call",
        "member_approval_allow",
        json!({"approvalId":"route"}),
    );
    request["branchId"] = json!("other");
    c.notice("approval.request", request);
    let detail = c.call(DETAIL).await;
    c.resolve_on("other", "approval-call", "deny");
    c.ok(&detail, json!({"state":"ended"}));
    let mut end = result(14, "call");
    end["data"]["results"][0]["result"] = json!({"content":"denied","isError":true});
    c.event("other", end);
    c.event("other", turn("turn", 15, Some("done")));
    h.request(90, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let first = h.frame().await;
    h.finish().await;
    assert_eq!(
        first["id"], 90,
        "No subject was ever sent on this connection: {first}"
    );
}

fn turn_approval(id: &str) -> Value {
    let mut params = approval(id, "shell", json!({"command":"echo hi"}));
    params["source"] = json!({"kind":"turn","turn_id":"turn"});
    params
}

#[tokio::test]
async fn v1_turn_permission_keeps_the_same_payload_as_a_synthetic_tool() {
    #[derive(serde::Deserialize)]
    struct Request {
        method: String,
        params: Box<serde_json::value::RawValue>,
    }
    let mut payloads = Vec::new();
    for params in [
        approval("external", "shell", json!({"command":"echo hi"})),
        turn_approval("external"),
    ] {
        let (mut h, c) = client(false, json!({})).await;
        c.notice("approval.request", params);
        let mut line = String::new();
        timeout_at(h.deadline, h.peer.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let request: Request = serde_json::from_str(&line).unwrap();
        assert_eq!(request.method, PERMISSION);
        let params: Value = serde_json::from_str(request.params.get()).unwrap();
        assert_eq!(
            params["toolCall"]["toolCallId"],
            json!(["approval", "session", "main", "approval-external", ""]).to_string()
        );
        payloads.push(request.params);
        h.finish().await;
    }
    assert_eq!(payloads[0].get().as_bytes(), payloads[1].get().as_bytes());
}

async fn waiting_turn_permissions() -> (Harness, Controls, Value, Value) {
    let (mut h, c) = client(true, json!({})).await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    c.notice("approval.request", turn_approval("first"));
    let first = h.blocked(PERMISSION).await;
    assert!(first["params"].get("subject").is_none(), "{first}");
    c.notice("approval.request", turn_approval("second"));
    let second = h.frame().await;
    assert_eq!(second["method"], PERMISSION, "{second}");
    (h, c, first, second)
}

#[tokio::test]
async fn turn_permissions_wait_for_the_last_decision_and_withdraw_at_turn_end() {
    for decision in ["allow", "deny", "end"] {
        let (mut h, mut c, first, second) = waiting_turn_permissions().await;
        c.resolve("approval-first", "allow");
        h.withdrawn(&first).await;
        assert!(updates_until_list(&mut h, &mut c).await.is_empty());
        if decision == "end" {
            c.event("main", turn("turn", 10, Some("done")));
            h.withdrawn(&second).await;
            h.state("idle").await;
        } else {
            c.resolve("approval-second", decision);
            h.withdrawn(&second).await;
            h.state("running").await;
        }
        h.barrier(&mut c, 5).await;
        h.finish().await;
    }
}

async fn resume_turn_permissions() -> (Harness, Controls, Value, Value) {
    let (mut h, mut c, first, second) = waiting_turn_permissions().await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":9,"origin":"acp"}))
        .await;
    let directory = c.call("session.branches").await;
    c.resolve("approval-first", "deny");
    h.withdrawn(&first).await;
    (h, c, directory, second)
}

async fn finish_turn_permission_resume(
    h: &mut Harness,
    c: &mut Controls,
    directory: Value,
    state: &str,
) {
    c.ok(
        &directory,
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":9,"state":"open"}]}),
    );
    h.state(state).await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], 3, "{reply}");
    assert!(reply["result"].is_object(), "{reply}");
    assert!(updates_until_list(h, c).await.is_empty());
}

#[tokio::test]
async fn resume_turn_permissions_keeps_waiting_after_one_denial() {
    let (mut h, mut c, directory, second) = resume_turn_permissions().await;
    finish_turn_permission_resume(&mut h, &mut c, directory, "requires_action").await;
    c.resolve("approval-second", "allow");
    h.withdrawn(&second).await;
    h.state("running").await;
    h.barrier(&mut c, 5).await;
    h.finish().await;
}

#[tokio::test]
async fn resume_turn_permissions_reports_running_once_when_both_settle() {
    let (mut h, mut c, directory, second) = resume_turn_permissions().await;
    c.resolve("approval-second", "allow");
    h.withdrawn(&second).await;
    finish_turn_permission_resume(&mut h, &mut c, directory, "running").await;
    h.finish().await;
}

#[tokio::test]
async fn refused_file_grant_waits_for_replay_and_survives_a_failed_resume() {
    for outcome in ["complete", "failed", "cancelled", "settled"] {
        let (mut h, mut c) = client(true, json!({})).await;
        let start = turn("turn", 9, None);
        let call = batch(
            10,
            json!([{"id":"file","name":"read","input":{"path":"/outside/item"}}]),
        );
        c.event("main", start.clone());
        c.event("main", call.clone());
        h.state("running").await;
        c.notice("approval.request", file_approval());
        let first = h.blocked(PERMISSION).await;
        h.respond(&first, selected("allow_session")).await;
        let grant = c.call("approval.respond").await;
        let read = resume::begin(&mut h, &mut c, 3).await;
        c.reject_answer(&grant, "target changed").await;
        if outcome == "settled" {
            c.resolve("approval-file", "deny");
        }
        match outcome {
            "failed" => c.reject(&read, "failed"),
            "cancelled" => {
                send(
                    &mut h.writer,
                    json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
                )
                .await
            }
            _ => {
                c.ok(&read, page(10, json!([start, call])));
                c.directory("main").await;
                h.tool_status("main", "file", "pending").await;
                assert_eq!(
                    h.frame().await["params"]["update"]["sessionUpdate"],
                    "replay_complete"
                );
            }
        }
        let response = h.answer(3).await;
        assert_eq!(
            response["error"].is_object(),
            matches!(outcome, "failed" | "cancelled"),
            "{response}"
        );
        if outcome != "settled" {
            let retry = h.interaction(PERMISSION).await;
            assert_eq!(retry["params"]["subject"], first["params"]["subject"]);
            assert_once_options(&retry);
            h.respond(&retry, selected("reject_once")).await;
            c.answer("approval.respond", json!({})).await;
        }
        h.barrier(&mut c, 4).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn failed_stop_does_not_reopen_a_refused_grant_before_replay() {
    for settled in [false, true] {
        let (mut h, mut c) = client(true, json!({})).await;
        let start = turn("turn", 9, None);
        let call = batch(
            10,
            json!([{"id":"file","name":"read","input":{"path":"/outside/item"}}]),
        );
        c.event("main", start.clone());
        c.event("main", call.clone());
        h.state("running").await;
        c.notice("approval.request", file_approval());
        let first = h.blocked(PERMISSION).await;
        h.respond(&first, selected("allow_session")).await;
        let grant = c.call("approval.respond").await;
        let read = resume::begin(&mut h, &mut c, 3).await;
        c.reject_answer(&grant, "target changed").await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        c.reject(&stop, "connection_busy");
        h.barrier(&mut c, 5).await;
        if settled {
            c.resolve("approval-file", "deny");
        }
        c.ok(&read, page(10, json!([start, call])));
        c.directory("main").await;
        h.tool_status("main", "file", "pending").await;
        assert_eq!(
            h.frame().await["params"]["update"]["sessionUpdate"],
            "replay_complete"
        );
        assert!(h.answer(3).await["result"].is_object());
        if !settled {
            let retry = h.interaction(PERMISSION).await;
            assert_once_options(&retry);
            h.respond(&retry, selected("reject_once")).await;
            c.answer("approval.respond", json!({})).await;
        }
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn failed_stop_reopens_a_turn_approval_once_after_replay() {
    for refused in [false, true] {
        let (mut h, mut c) = client(true, json!({})).await;
        let start = turn("turn", 9, None);
        c.event("main", start.clone());
        h.state("running").await;
        c.notice("approval.request", turn_approval("external"));
        let first = h.blocked(PERMISSION).await;
        let answer = if refused {
            h.respond(&first, selected("allow_once")).await;
            Some(c.call("approval.respond").await)
        } else {
            None
        };
        let read = resume::begin(&mut h, &mut c, 3).await;
        if let Some(answer) = answer {
            c.reject_answer(&answer, "connection_busy").await;
        }
        h.cancel().await;
        let stop = c.call("session.stop").await;
        if !refused {
            h.withdrawn(&first).await;
        }
        c.reject(&stop, "connection_busy");
        h.barrier(&mut c, 5).await;
        c.ok(&read, page(9, json!([start])));
        c.directory("main").await;
        assert_eq!(
            h.frame().await["params"]["update"]["sessionUpdate"],
            "replay_complete"
        );
        assert!(h.answer(3).await["result"].is_object());
        let retry = h.frame().await;
        assert_eq!(retry["method"], PERMISSION, "{retry}");
        assert_ne!(retry["id"], first["id"]);
        let params = &retry["params"];
        assert!(params.get("subject").is_none(), "{params}");
        assert!(!params["title"].as_str().unwrap().is_empty());
        assert_eq!(params["title"], first["params"]["title"]);
        let description = params["description"].as_str().unwrap();
        assert!(description.contains("Needs review"), "{params}");
        assert_eq!(description.contains("connection_busy"), refused);
        assert_once_options(&retry);
        h.respond(&retry, selected("reject_once")).await;
        let denial = c.call("approval.respond").await;
        assert_eq!(denial["params"]["requestId"], "approval-external");
        c.ok(&denial, json!({}));
        c.resolve("approval-external", "deny");
        h.state("running").await;
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}
