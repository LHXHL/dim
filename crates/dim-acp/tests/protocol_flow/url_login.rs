use super::*;

const URL_ID: &str = r#"["dim","fixture","device","url"]"#;

async fn initialize(
    v2: bool,
    terminal: bool,
    browser: bool,
    elicitation: Option<Value>,
    begin: bool,
    device: bool,
    listener: Option<std::sync::Arc<UnixListener>>,
) -> (Harness, Controls) {
    let redirect = if browser {
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}/callback", reserved.local_addr().unwrap())
    } else {
        String::new()
    };
    let (mut peer, mut server) = start_at(
        Daemon::Login { browser, begin },
        v2,
        65536,
        redirect,
        listener,
    )
    .await;
    let mut caps = json!({});
    if terminal {
        caps["auth"] = if v2 {
            json!({"terminal":{}})
        } else {
            json!({"terminal":true})
        };
    }
    if let Some(value) = &elicitation {
        caps["elicitation"] = value.clone();
    }
    let params = if v2 {
        json!({"protocolVersion":2,"info":{"name":"client","version":"1"},"capabilities":caps})
    } else {
        json!({"protocolVersion":1,"clientCapabilities":caps})
    };
    peer.request(1, "initialize", params).await;
    let methods = if device {
        json!(["device", "browser"])
    } else {
        json!(["browser"])
    };
    server
        .answer(
            "account.providers",
            json!([{
                "providerId":"fixture","displayName":"Fixture","loginMethods":methods
            }]),
        )
        .await;
    server
        .answer("account.status", json!({"account":null}))
        .await;
    let init = peer.frame().await;
    assert_eq!(
        init["result"]["protocolVersion"],
        if v2 { 2 } else { 1 },
        "{init}"
    );
    let expected = if elicitation.is_some_and(|e| e["url"].is_object()) {
        (begin && device).then_some(URL_ID)
    } else if terminal {
        Some(TERMINAL_ID)
    } else {
        browser.then_some(PROVIDER_ID)
    };
    if let Some(id) = expected {
        let mut method =
            json!({"name":if id==PROVIDER_ID {"Fixture (browser)"} else {"Fixture (device)"}});
        method[if v2 { "methodId" } else { "id" }] = json!(id);
        if id == TERMINAL_ID {
            method["type"] = json!("terminal");
            method["args"] = json!(["dimcode", "--auth-setup", id]);
        } else if v2 {
            method["type"] = json!("agent");
        }
        assert_eq!(init["result"]["authMethods"], json!([method]), "{init}");
    } else if v2 {
        assert!(init["result"].get("authMethods").is_none(), "{init}");
    } else {
        assert_eq!(init["result"]["authMethods"], json!([]));
    }
    (peer, server)
}

#[tokio::test]
async fn offers_one_supported_method_per_provider() {
    for v2 in [false, true] {
        for terminal in [false, true] {
            for browser in [false, true] {
                for elicitation in [
                    None,
                    Some(json!(null)),
                    Some(json!({})),
                    Some(json!({"url":null})),
                    Some(json!({"form":{}})),
                    Some(json!({"url":{}})),
                ] {
                    let (peer, _server) =
                        initialize(v2, terminal, browser, elicitation, true, true, None).await;
                    peer.finish().await;
                }
            }
        }
        for (begin, device) in [(false, true), (true, false)] {
            let (peer, _server) =
                initialize(v2, true, true, Some(json!({"url":{}})), begin, device, None).await;
            peer.finish().await;
        }
    }
}

const VERIFY: &str = "http://127.0.0.1/CANARY_VERIFY_URI";
const COMPLETE: &str = "https://fixture.invalid/CANARY_COMPLETE?user_code=CANARY_USER_CODE";
const SECRET: &str = "CANARY_ACCESS_TOKEN CANARY_REFRESH_TOKEN CANARY_CALLBACK_CODE";

fn login(v2: bool) -> &'static str {
    if v2 { "auth/login" } else { "authenticate" }
}

async fn begin(v2: bool, id: &Value, attempt: &str, url: Option<&str>) -> (Harness, Controls) {
    begin_at(v2, id, attempt, url, None).await
}

async fn begin_at(
    v2: bool,
    id: &Value,
    attempt: &str,
    url: Option<&str>,
    listener: Option<std::sync::Arc<UnixListener>>,
) -> (Harness, Controls) {
    let (mut peer, mut server) = initialize(
        v2,
        false,
        false,
        Some(json!({"url":{}})),
        true,
        true,
        listener,
    )
    .await;
    send(
        &mut peer.writer,
        json!({"jsonrpc":"2.0","method":login(v2),"id":id,
        "params":{"methodId":URL_ID}}),
    )
    .await;
    server
        .answer("account.status", json!({"account":null}))
        .await;
    let call = server.call("account.login.begin").await;
    assert_eq!(
        call["params"],
        json!({"providerId":"fixture","directory":"https://fixture.invalid"})
    );
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 30_000;
    let mut device = json!({"attemptId":attempt,"verificationUri":VERIFY,
        "userCode":"CANARY_USER_CODE","expiresAt":expires});
    if let Some(url) = url {
        device["verificationUriComplete"] = json!(url);
    }
    server.ok(&call, device);
    (peer, server)
}

async fn question(peer: &mut Harness, id: &Value, attempt: &str, url: &str) -> Value {
    let ask = peer.frame().await;
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    assert_eq!(
        ask["params"],
        json!({"mode":"url","requestId":id,"elicitationId":attempt,
        "url":url,"message":"Sign in to Fixture and confirm code: CANARY_USER_CODE"})
    );
    ask["id"].clone()
}

async fn cancel_attempt(server: &mut Controls, attempt: &str) {
    let call = server.call("account.login.cancel").await;
    assert_eq!(
        call["params"],
        json!({"providerId":"fixture","attemptId":attempt})
    );
    server.ok(&call, json!({}));
}

fn failed(frame: &Value, v2: bool) {
    assert_eq!(
        frame["error"]["code"],
        if v2 { -32000 } else { -32001 },
        "{frame}"
    );
    if !v2 {
        assert_eq!(frame["error"]["data"]["code"], "authentication_failed");
    }
    assert!(!frame.to_string().contains("CANARY"));
}

#[tokio::test]
async fn rejects_unsafe_verification_addresses_before_asking() {
    for v2 in [false, true] {
        for url in [
            "http://fixture.invalid/CANARY",
            "https://name:pass@fixture.invalid/CANARY",
            "https://fixture.invalid/#CANARY",
            "https://fixture.invalid/\nCANARY",
            "file:///CANARY",
            "CANARY",
            "http://localhost.example/CANARY",
        ] {
            let (mut peer, mut server) = begin(v2, &json!(2), "invalid", Some(url)).await;
            cancel_attempt(&mut server, "invalid").await;
            let response = peer.frame().await;
            assert_eq!(response["id"], 2);
            failed(&response, v2);
            peer.finish().await;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Accept,
    Decline,
    Dismiss,
    Unknown,
    RpcError,
    Malformed,
    Completed,
    Failed,
    Expired,
    Cancelled,
    MissingAccount,
    StatusError,
    Deadline,
    CancelLogin,
    Eof,
    Stop,
    Disconnect,
    Losses(u64),
    AccountAndDisconnect,
    AccountAndCancel,
    AccountAndAccept,
}

use Event::*;

struct Expected {
    withdraw: bool,
    complete: bool,
    cancellations: usize,
    code: Option<i32>,
}

fn oracle(v2: bool, trace: &[Event]) -> Expected {
    let mut pending = true;
    for (i, &event) in trace.iter().enumerate() {
        match event {
            Accept => {
                pending = false;
                continue;
            }
            Decline | Dismiss | Unknown | RpcError | Malformed if !pending => continue,
            Decline | Dismiss | Unknown | RpcError | Malformed | AccountAndAccept => {
                pending = false
            }
            _ => {}
        }
        let confirmed = matches!(
            event,
            Completed | AccountAndDisconnect | AccountAndCancel | AccountAndAccept
        );
        let terminal = confirmed || matches!(event, Failed | Expired | Cancelled | MissingAccount);
        let lost_receipts = trace[i + 1..]
            .iter()
            .filter(|e| matches!(e, Disconnect | Losses(_)))
            .count();
        return Expected {
            withdraw: pending,
            complete: confirmed,
            cancellations: if terminal { 0 } else { 1 + lost_receipts },
            code: match event {
                _ if confirmed => None,
                CancelLogin | Eof | Stop => Some(-32800),
                _ => Some(if v2 { -32000 } else { -32001 }),
            },
        };
    }
    panic!("incomplete trace")
}

async fn run_trace(v2: bool, id: Value, trace: &[Event], delay: Duration) {
    let expected = oracle(v2, trace);
    let uri = if id.is_string() { Some(COMPLETE) } else { None };
    let (mut peer, mut server) = begin(v2, &id, "owned", uri).await;
    let child = question(&mut peer, &id, "owned", uri.unwrap_or(VERIFY)).await;
    let mut poll = server.call("account.login.status").await;
    assert_eq!(
        poll["params"],
        json!({"attemptId":"owned","providerId":"fixture"})
    );
    let mut held: Option<Value> = None;
    let mut cancellations = 0;
    for &event in trace {
        tokio::time::advance(delay).await;
        let answer = |action: &str| json!({"jsonrpc":"2.0","id":child,"result":{"action":action}});
        if let Some(call) = held.take() {
            match event {
                Disconnect | Losses(_) => {
                    let count = if let Losses(n) = event { n } else { 1 };
                    server.frames.send(json!(count)).unwrap();
                    assert_eq!(server.next_method().await, "reconnected");
                    if call["method"] == "account.login.cancel" {
                        let retry = server.call("account.login.cancel").await;
                        assert_eq!(retry["params"], call["params"]);
                        held = Some(retry);
                        cancellations += 1;
                    }
                }
                Deadline => tokio::time::advance(Duration::from_secs(31)).await,
                Eof => peer.shutdown().await,
                StatusError => server.reject(&call, SECRET),
                CancelLogin => {
                    send(
                        &mut peer.writer,
                        json!({"jsonrpc":"2.0","method":"$/cancel_request",
                    "params":{"requestId":id}}),
                    )
                    .await;
                    held = Some(call);
                }
                Completed | Failed => {
                    server.ok(
                        &poll,
                        json!({"status":if event==Completed {"completed"} else {"failed"}}),
                    );
                    held = Some(call);
                }
                _ => panic!("unsupported late event {event:?}"),
            }
            continue;
        }
        match event {
            Accept => {
                send(&mut peer.writer, answer("accept")).await;
                server.ok(&poll, json!({"status":"pending"}));
                poll = server.call("account.login.status").await;
                continue;
            }
            Decline => send(&mut peer.writer, answer("decline")).await,
            Dismiss => send(&mut peer.writer, answer("cancel")).await,
            Unknown => send(&mut peer.writer, answer("later")).await,
            RpcError => {
                send(
                    &mut peer.writer,
                    json!({"jsonrpc":"2.0","id":child,
                "error":{"code":if id.is_string(){-32601}else{-32602},"message":SECRET}}),
                )
                .await
            }
            Malformed => {
                send(
                    &mut peer.writer,
                    json!({"jsonrpc":"2.0","id":child,
                "result":{"bad":SECRET}}),
                )
                .await
            }
            AccountAndCancel | AccountAndDisconnect | AccountAndAccept => {
                server.ok(&poll, json!({"status":"completed"}));
                server.answer("account.status", json!({"account":{}})).await;
                if event == AccountAndAccept {
                    server.frames.send(json!(true)).unwrap();
                    assert_eq!(server.next_method().await, "written");
                    send(&mut peer.writer, answer("accept")).await;
                    held = Some(server.call("provider.refresh").await);
                } else if event == AccountAndDisconnect {
                    server.frames.send(json!("fixture")).unwrap();
                    assert_eq!(server.next_method().await, "reconnected");
                } else {
                    server.frames.send(Value::Null).unwrap();
                    assert_eq!(server.next_method().await, "read");
                    send(
                        &mut peer.writer,
                        json!({"jsonrpc":"2.0","method":"$/cancel_request",
                        "params":{"requestId":id}}),
                    )
                    .await;
                }
            }
            Completed | MissingAccount => {
                server.ok(&poll, json!({"status":"completed"}));
                server
                    .answer(
                        "account.status",
                        json!({"account":(event==Completed).then(||json!({}))}),
                    )
                    .await;
                if event == Completed {
                    let refresh = server.call("provider.refresh").await;
                    assert_eq!(refresh["params"], json!({"providerId":"fixture"}));
                    held = Some(refresh);
                }
            }
            Failed | Expired | Cancelled => server.ok(
                &poll,
                json!({"status":match event {
                Failed=>"failed",Expired=>"expired",_=>"cancelled"},"error":SECRET}),
            ),
            StatusError => server.reject(&poll, SECRET),
            Deadline => tokio::time::advance(Duration::from_secs(31)).await,
            CancelLogin => {
                send(
                    &mut peer.writer,
                    json!({"jsonrpc":"2.0","method":"$/cancel_request",
                "params":{"requestId":id}}),
                )
                .await
            }
            Eof => peer.shutdown().await,
            Stop => {
                tokio::join!(peer.dispose(), cancel_attempt(&mut server, "owned"));
            }
            Disconnect | Losses(_) => {
                server
                    .frames
                    .send(if let Losses(n) = event {
                        json!(n)
                    } else {
                        json!("replacement")
                    })
                    .unwrap();
                assert_eq!(server.next_method().await, "reconnected");
            }
        }
        if matches!(
            event,
            Decline
                | Dismiss
                | Unknown
                | RpcError
                | Malformed
                | StatusError
                | Deadline
                | CancelLogin
                | Eof
                | Disconnect
                | Losses(_)
        ) {
            let call = server.call("account.login.cancel").await;
            assert_eq!(
                call["params"],
                json!({"providerId":"fixture","attemptId":"owned"})
            );
            held = Some(call);
        }
        if event == Stop
            || held
                .as_ref()
                .is_some_and(|call| call["method"] == "account.login.cancel")
        {
            cancellations += 1;
        }
    }
    assert_eq!(cancellations, expected.cancellations, "{trace:?}");
    if let Some(call) = held {
        server.ok(&call, json!({}));
    }
    if expected.complete {
        assert_eq!(
            peer.frame().await,
            json!({"jsonrpc":"2.0","method":"elicitation/complete",
            "params":{"elicitationId":"owned"}})
        );
    }
    if expected.withdraw {
        assert_eq!(
            peer.frame().await,
            json!({"jsonrpc":"2.0","method":"$/cancel_request",
            "params":{"requestId":child}}),
            "{trace:?}"
        );
    }
    let response = peer.frame().await;
    assert_eq!(response["id"], id, "{trace:?} {response}");
    assert!(!response.to_string().contains("CANARY"));
    match expected.code {
        None => assert_eq!(response["result"], json!({})),
        Some(code) => {
            assert_eq!(response["error"]["code"], code, "{trace:?} {response}");
            if code != -32800 {
                failed(&response, v2);
            }
        }
    }
    let _ = peer.writer.shutdown().await;
    assert_eq!(peer.read_frame().await, None);
    peer.finish().await;
    if trace.contains(&AccountAndCancel)
        && let Ok(refresh) = server.native.try_recv()
    {
        assert_eq!(refresh["method"], "provider.refresh");
        assert_eq!(refresh["params"], json!({"providerId":"fixture"}));
    }
    assert!(server.native.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn settled_and_pending_questions_end_before_login_without_logging_secrets() {
    let logs = std::sync::Mutex::new(Vec::new());
    let logs = std::sync::Arc::new(logs);
    let sink = logs.clone();
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || Capture(sink.clone()))
            .finish(),
    );
    for v2 in [false, true] {
        for event in [
            Decline,
            Dismiss,
            Unknown,
            RpcError,
            Malformed,
            Completed,
            Failed,
            Expired,
            Cancelled,
            MissingAccount,
            StatusError,
            Deadline,
            CancelLogin,
            Eof,
            Stop,
            Disconnect,
        ] {
            run_trace(v2, json!("login"), &[event], Duration::ZERO).await;
            if !matches!(event, Decline | Dismiss | Unknown | RpcError | Malformed) {
                run_trace(v2, json!(77), &[Accept, event], Duration::ZERO).await;
            }
        }
    }
    tracing::trace!("fixture trace enabled");
    let logs = logs.lock().unwrap();
    let logs = String::from_utf8_lossy(&logs);
    assert!(logs.contains("fixture trace enabled"));
    assert!(!logs.contains("CANARY"));
}

#[tokio::test(start_paused = true)]
async fn confirmed_account_completes_a_simultaneous_acceptance() {
    for v2 in [false, true] {
        run_trace(v2, json!(2), &[AccountAndAccept], Duration::ZERO).await;
    }
}

#[tokio::test(start_paused = true)]
async fn seeded_login_traces_match_the_request_lifetime() {
    for seed in 1..=200_u64 {
        let mut state = seed;
        let mut draw = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            state >> 32
        };
        let v2 = draw() % 2 == 0;
        let id = if draw() % 2 == 0 {
            json!(seed)
        } else {
            json!(seed.to_string())
        };
        let mut trace = Vec::new();
        let accepted = draw() % 2 == 0;
        if accepted {
            trace.push(Accept);
        }
        if draw() % 5 == 0 {
            trace.push(match draw() % 3 {
                0 if !accepted => AccountAndAccept,
                1 => AccountAndCancel,
                _ => AccountAndDisconnect,
            });
            run_trace(v2, id, &trace, Duration::ZERO).await;
            continue;
        }
        let choices = &[
            Completed,
            Deadline,
            CancelLogin,
            StatusError,
            Disconnect,
            Losses(2 + draw() % 3),
            Decline,
            Dismiss,
            Unknown,
            RpcError,
            Malformed,
        ];
        let first = choices[draw() as usize % if accepted { 6 } else { choices.len() }];
        trace.push(first);
        if !matches!(first, Completed | StatusError | Disconnect | Losses(_)) {
            trace.push(if draw() % 2 == 0 { Completed } else { Failed });
        }
        if first != CancelLogin && draw() % 2 == 0 {
            trace.push(CancelLogin);
        }
        let last = [
            StatusError,
            Disconnect,
            Losses(2 + draw() % 3),
            Eof,
            Deadline,
        ];
        trace.push(last[draw() as usize % if first == Deadline { 4 } else { 5 }]);
        let delay = if draw() % 2 == 0 { 0 } else { draw() % 1000 };
        run_trace(v2, id, &trace, Duration::from_micros(delay)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn simultaneous_logins_own_only_their_attempt_and_already_signed_in_is_noop() {
    for v2 in [false, true] {
        let id = json!("same");
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let server = bind_server(&home);
        let (mut first, mut a) = begin_at(
            v2,
            &id,
            "first",
            Some("http://[::1]/device"),
            Some(server.clone()),
        )
        .await;
        let (mut second, mut b) = begin_at(
            v2,
            &id,
            "second",
            Some("http://localhost/device"),
            Some(server),
        )
        .await;
        let child = question(&mut first, &id, "first", "http://[::1]/device").await;
        let other = question(&mut second, &id, "second", "http://localhost/device").await;
        first
            .request(3, login(v2), json!({"methodId":URL_ID}))
            .await;
        let busy = first.frame().await;
        assert_eq!(busy["id"], 3);
        assert_eq!(busy["error"]["code"], -32001);
        assert_eq!(busy["error"]["data"]["code"], "session_busy");
        send(
            &mut first.writer,
            json!({"jsonrpc":"2.0","id":child,"result":{"action":"cancel"}}),
        )
        .await;
        cancel_attempt(&mut a, "first").await;
        failed(&first.frame().await, v2);
        send(
            &mut second.writer,
            json!({"jsonrpc":"2.0","id":other,"result":{"action":"accept"}}),
        )
        .await;
        let status = b.call("account.login.status").await;
        assert_eq!(status["params"]["attemptId"], "second");
        b.ok(&status, json!({"status":"completed"}));
        b.answer("account.status", json!({"account":{}})).await;
        let refresh = b.call("provider.refresh").await;
        b.reject(&refresh, SECRET);
        assert_eq!(second.frame().await["params"]["elicitationId"], "second");
        assert_eq!(second.frame().await["result"], json!({}));
        second
            .request(4, login(v2), json!({"methodId":URL_ID}))
            .await;
        b.answer("account.status", json!({"account":{}})).await;
        assert_eq!(
            second.frame().await,
            json!({"jsonrpc":"2.0","id":4,"result":{}})
        );
        first
            .request(4, login(v2), json!({"methodId":URL_ID}))
            .await;
        a.answer("account.status", json!({"account":{}})).await;
        assert_eq!(
            first.frame().await,
            json!({"jsonrpc":"2.0","id":4,"result":{}})
        );
        first.finish().await;
        second.finish().await;
    }
}

#[tokio::test]
async fn invalid_request_and_method_ids_cannot_start_device_login() {
    for v2 in [false, true] {
        let (mut peer, mut server) =
            initialize(v2, true, true, Some(json!({"url":{}})), true, true, None).await;
        for id in [PROVIDER_ID, TERMINAL_ID, "unknown"] {
            peer.request(3, login(v2), json!({"methodId":id})).await;
            assert_eq!(peer.frame().await["error"]["code"], -32602);
        }
        if !v2 {
            send(
                &mut peer.writer,
                json!({"jsonrpc":"2.0","id":null,"method":"authenticate",
                "params":{"methodId":URL_ID}}),
            )
            .await;
            assert_eq!(peer.frame().await["error"]["code"], -32600);
        }
        peer.finish().await;
        assert!(server.native.try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn cancelling_during_begin_replies_once_and_reclaims_the_late_attempt() {
    for v2 in [false, true] {
        let (mut peer, mut server) =
            initialize(v2, false, false, Some(json!({"url":{}})), true, true, None).await;
        peer.request(2, login(v2), json!({"methodId":URL_ID})).await;
        server
            .answer("account.status", json!({"account":null}))
            .await;
        let begin = server.call("account.login.begin").await;
        send(
            &mut peer.writer,
            json!({"jsonrpc":"2.0","method":"$/cancel_request",
            "params":{"requestId":2}}),
        )
        .await;
        let cancelled = peer.frame().await;
        assert_eq!(cancelled["id"], 2);
        assert_eq!(cancelled["error"]["code"], -32800);
        server.ok(
            &begin,
            json!({"attemptId":"late","userCode":"CANARY_USER_CODE",
            "verificationUri":VERIFY,"expiresAt":4102444800000_u64}),
        );
        cancel_attempt(&mut server, "late").await;
        peer.shutdown().await;
        assert_eq!(peer.read_frame().await, None);
        peer.finish().await;
    }
}

async fn pending_login(v2: bool, browser: bool) -> (Harness, Controls, Value) {
    let (peer, mut server) = if browser {
        let (mut peer, mut server) = initialize(v2, false, true, None, true, true, None).await;
        peer.request(2, login(v2), json!({"methodId":PROVIDER_ID}))
            .await;
        server
            .answer("account.status", json!({"account":null}))
            .await;
        let expires = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            + 30_000;
        server.answer("account.login.browser.begin",json!({"attemptId":"owned","authorizationUrl":"https://fixture.invalid/authorize","expiresAt":expires})).await;
        (peer, server)
    } else {
        let (mut peer, server) = begin(v2, &json!(2), "owned", None).await;
        let child = question(&mut peer, &json!(2), "owned", VERIFY).await;
        send(
            &mut peer.writer,
            json!({"jsonrpc":"2.0","id":child,"result":{"action":"accept"}}),
        )
        .await;
        (peer, server)
    };
    let poll = server.call("account.login.status").await;
    (peer, server, poll)
}

async fn interrupt(peer: &mut Harness, server: &mut Controls, event: Event) {
    match event {
        Disconnect => {
            server.frames.send(json!("fixture")).unwrap();
            assert_eq!(server.next_method().await, "reconnected");
        }
        CancelLogin => {
            send(
                &mut peer.writer,
                json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":2}}),
            )
            .await
        }
        Eof => peer.shutdown().await,
        _ => unreachable!(),
    }
}

async fn expect_login(peer: &mut Harness, code: Option<i32>) {
    let response = peer.frame().await;
    assert_eq!(response["id"], 2, "{response}");
    if let Some(code) = code {
        assert_eq!(response["error"]["code"], code, "{response}");
    } else {
        assert_eq!(response["result"], json!({}), "{response}");
    }
}

#[tokio::test(start_paused = true)]
async fn confirmed_login_survives_slow_refresh_and_late_events() {
    for v2 in [false, true] {
        for browser in [true, false] {
            for late in [Deadline, CancelLogin, Disconnect, Eof, StatusError] {
                let (mut peer, mut server, poll) = pending_login(v2, browser).await;
                server.ok(&poll, json!({"status":"completed"}));
                server.answer("account.status", json!({"account":{}})).await;
                let refresh = server.call("provider.refresh").await;
                let start = Instant::now();
                if !browser {
                    assert_eq!(peer.frame().await["method"], "elicitation/complete");
                    assert!(start.elapsed() < Duration::from_secs(1));
                }
                match late {
                    Deadline => {}
                    StatusError => server.reject(&refresh, SECRET),
                    _ => interrupt(&mut peer, &mut server, late).await,
                }
                expect_login(&mut peer, None).await;
                assert!(start.elapsed() <= Duration::from_millis(10_010));
                if late == Disconnect {
                    for probe_id in 4.. {
                        assert!(probe_id < 100, "gateway did not process the reconnect");
                        peer.request(probe_id, login(v2), json!({"methodId":"unknown"}))
                            .await;
                        let probe = peer.frame().await;
                        if probe["error"]["data"]["code"] != "daemon_unavailable" {
                            assert_eq!(probe["error"]["code"], -32602);
                            break;
                        }
                    }
                }
                if late != Eof {
                    peer.request(
                        3,
                        login(v2),
                        json!({"methodId":if browser{PROVIDER_ID}else{URL_ID}}),
                    )
                    .await;
                    server.answer("account.status", json!({"account":{}})).await;
                    assert_eq!(peer.frame().await["result"], json!({}));
                }
                peer.finish().await;
                assert!(server.native.try_recv().is_err());
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn disconnected_pending_login_cancels_once_after_reconnect() {
    for v2 in [false, true] {
        for browser in [false, true] {
            let (mut peer, mut server, _) = pending_login(v2, browser).await;
            interrupt(&mut peer, &mut server, Disconnect).await;
            cancel_attempt(&mut server, "owned").await;
            expect_login(
                &mut peer,
                Some(if v2 && !browser { -32000 } else { -32001 }),
            )
            .await;
            peer.finish().await;
            assert!(server.native.try_recv().is_err());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn disconnected_cleanup_retries_until_the_attempt_is_acknowledged() {
    for v2 in [false, true] {
        for browser in [false, true] {
            let (mut peer, mut server, _) = pending_login(v2, browser).await;
            interrupt(&mut peer, &mut server, CancelLogin).await;
            let call = server.call("account.login.cancel").await;
            assert_eq!(call["params"]["attemptId"], "owned");
            interrupt(&mut peer, &mut server, Disconnect).await;
            cancel_attempt(&mut server, "owned").await;
            expect_login(&mut peer, Some(-32800)).await;
            peer.finish().await;
            assert!(server.native.try_recv().is_err());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn completed_login_has_a_separate_account_confirmation_deadline() {
    for v2 in [false, true] {
        for browser in [false, true] {
            for timeout in [false, true] {
                let (mut peer, mut server, poll) = pending_login(v2, browser).await;
                tokio::time::advance(Duration::from_millis(28_750)).await;
                server.ok(&poll, json!({"status":"completed"}));
                let account = server.call("account.status").await;
                if timeout {
                    let start = Instant::now();
                    expect_login(&mut peer, Some(if v2 { -32000 } else { -32001 })).await;
                    assert!(
                        (Duration::from_millis(4_990)..=Duration::from_millis(5_010))
                            .contains(&start.elapsed())
                    );
                } else {
                    tokio::time::advance(Duration::from_millis(400)).await;
                    server.ok(&account, json!({"account":{}}));
                    server.answer("provider.refresh", json!({})).await;
                    if !browser {
                        assert_eq!(peer.frame().await["method"], "elicitation/complete");
                    }
                    expect_login(&mut peer, None).await;
                }
                peer.finish().await;
                assert!(server.native.try_recv().is_err());
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cleanup_waits_for_a_usable_connection_across_repeated_losses() {
    for v2 in [false, true] {
        for browser in [false, true] {
            let (mut peer, mut server, _) = pending_login(v2, browser).await;
            server.frames.send(json!(2)).unwrap();
            assert_eq!(server.next_method().await, "reconnected");
            cancel_attempt(&mut server, "owned").await;
            expect_login(
                &mut peer,
                Some(if v2 && !browser { -32000 } else { -32001 }),
            )
            .await;
            peer.finish().await;
            assert!(server.native.try_recv().is_err());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cleanup_can_reconnect_during_eof_drain() {
    for v2 in [false, true] {
        for browser in [false, true] {
            let (mut peer, mut server, _) = pending_login(v2, browser).await;
            server.frames.send(json!("fixture")).unwrap();
            expect_login(
                &mut peer,
                Some(if v2 && !browser { -32000 } else { -32001 }),
            )
            .await;
            peer.shutdown().await;
            assert_eq!(server.next_method().await, "reconnected");
            cancel_attempt(&mut server, "owned").await;
            peer.finish().await;
            assert!(server.native.try_recv().is_err());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cleanup_can_reconnect_when_temporary_routes_end_the_gateway() {
    for v2 in [false, true] {
        let (mut peer, mut server, _) = pending_login(v2, false).await;
        peer.request(5, "providers/disable", json!({"providerId":"fixture"}))
            .await;
        server.answer("provider.routes.disable", json!(true)).await;
        assert_eq!(peer.frame().await["result"], json!({}));
        server.frames.send(json!("fixture")).unwrap();
        assert_eq!(server.next_method().await, "reconnected");
        cancel_attempt(&mut server, "owned").await;
        assert_connection_failed(peer).await;
        assert!(server.native.try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn confirmed_account_wins_over_immediate_disconnect() {
    for v2 in [false, true] {
        for browser in [false, true] {
            let (mut peer, mut server, poll) = pending_login(v2, browser).await;
            server.ok(&poll, json!({"status":"completed"}));
            server.answer("account.status", json!({"account":{}})).await;
            server.frames.send(json!("fixture")).unwrap();
            if !browser {
                assert_eq!(peer.frame().await["method"], "elicitation/complete");
            }
            expect_login(&mut peer, None).await;
            assert_eq!(server.next_method().await, "reconnected");
            peer.finish().await;
            assert!(server.native.try_recv().is_err());
        }
    }
}

async fn starting(v2: bool, browser: bool) -> (Harness, Controls, Value) {
    let (mut peer, mut server) = initialize(
        v2,
        false,
        browser,
        (!browser).then(|| json!({"url":{}})),
        true,
        true,
        None,
    )
    .await;
    peer.request(
        2,
        login(v2),
        json!({"methodId":if browser {PROVIDER_ID}else{URL_ID}}),
    )
    .await;
    server
        .answer("account.status", json!({"account":null}))
        .await;
    let start = server
        .call(if browser {
            "account.login.browser.begin"
        } else {
            "account.login.begin"
        })
        .await;
    (peer, server, start)
}

fn started(server: &Controls, call: &Value, id: &str) {
    let mut result = json!({"attemptId":id,"expiresAt":4102444800000_u64});
    if call["method"] == "account.login.browser.begin" {
        result["authorizationUrl"] = json!("https://fixture.invalid/login");
    } else {
        result["verificationUri"] = json!(VERIFY);
        result["userCode"] = json!("CANARY_USER_CODE");
    }
    server.ok(call, result);
}

async fn browser_exchange(v2: bool) -> (Harness, Controls, tokio::net::TcpStream, Value) {
    let (peer, mut server, start) = starting(v2, true).await;
    let address = start["params"]["redirectUri"]
        .as_str()
        .unwrap()
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/callback")
        .unwrap();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    started(&server, &start, "owned");
    stream
        .write_all(b"GET /callback?code=CANARY_HTTP HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let exchange = server.call("account.login.browser.complete").await;
    (peer, server, stream, exchange)
}

#[tokio::test(start_paused = true)]
async fn completed_browser_exchange_survives_immediate_disconnect() {
    for v2 in [false, true] {
        let (mut peer, mut server, mut stream, exchange) = browser_exchange(v2).await;
        server.ok(&exchange, json!({"account":{}}));
        interrupt(&mut peer, &mut server, Disconnect).await;
        let mut http = String::new();
        timeout_at(peer.deadline, stream.read_to_string(&mut http))
            .await
            .unwrap()
            .unwrap();
        assert!(http.starts_with("HTTP/1.1 200 OK\r\n"), "{http:?}");
        expect_login(&mut peer, Some(-32001)).await;
        peer.finish().await;
        assert!(server.native.try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn interrupted_browser_exchange_sends_an_http_error_before_closing() {
    for v2 in [false, true] {
        for event in [CancelLogin, Eof, Stop, Disconnect, StatusError] {
            let (mut peer, mut server, mut stream, exchange) = browser_exchange(v2).await;
            match event {
                Stop => {
                    tokio::join!(peer.dispose(), cancel_attempt(&mut server, "owned"));
                }
                StatusError => server.reject(&exchange, "rejected"),
                _ => interrupt(&mut peer, &mut server, event).await,
            }
            let mut http = String::new();
            timeout_at(peer.deadline, stream.read_to_string(&mut http))
                .await
                .unwrap()
                .unwrap();
            assert!(
                http.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{event:?} {http:?}"
            );
            if event != Stop {
                cancel_attempt(&mut server, "owned").await;
            }
            expect_login(
                &mut peer,
                Some(match event {
                    Disconnect => -32001,
                    StatusError if v2 => -32000,
                    StatusError => -32001,
                    _ => -32800,
                }),
            )
            .await;
            peer.finish().await;
            assert!(server.native.try_recv().is_err());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cancelling_begin_releases_the_provider_and_callback_before_the_late_reply() {
    for v2 in [false, true] {
        for browser in [false, true] {
            let (mut peer, mut server, start) = starting(v2, browser).await;
            interrupt(&mut peer, &mut server, CancelLogin).await;
            expect_login(&mut peer, Some(-32800)).await;
            if v2 {
                peer.request(3, "auth/logout", json!({})).await;
                server.answer("account.logout", json!({})).await;
                assert_eq!(peer.frame().await["result"], json!({}));
            }
            peer.request(
                4,
                login(v2),
                json!({"methodId":if browser {PROVIDER_ID}else{URL_ID}}),
            )
            .await;
            server
                .answer("account.status", json!({"account":null}))
                .await;
            let retry = server.call(start["method"].as_str().unwrap()).await;
            assert_eq!(retry["params"], start["params"]);
            started(&server, &retry, "retry");
            if !browser {
                question(&mut peer, &json!(4), "retry", VERIFY).await;
            }
            let status = server.call("account.login.status").await;
            assert_eq!(status["params"]["attemptId"], "retry");
            server.ok(&status, json!({"status":"completed"}));
            server.answer("account.status", json!({"account":{}})).await;
            server.answer("provider.refresh", json!({})).await;
            if !browser {
                assert_eq!(
                    peer.frame().await,
                    json!({"jsonrpc":"2.0","method":"elicitation/complete","params":{"elicitationId":"retry"}})
                );
                assert_eq!(peer.frame().await["method"], "$/cancel_request");
            }
            assert_eq!(
                peer.frame().await,
                json!({"jsonrpc":"2.0","id":4,"result":{}})
            );
            started(&server, &start, "late");
            cancel_attempt(&mut server, "late").await;
            peer.shutdown().await;
            assert_eq!(peer.read_frame().await, None);
            peer.finish().await;
            assert!(server.native.try_recv().is_err());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cleanup_stops_after_any_reply_or_two_seconds_online() {
    for v2 in [false, true] {
        for event in [Completed, StatusError, Deadline] {
            let (mut peer, mut server, _) = pending_login(v2, false).await;
            interrupt(&mut peer, &mut server, CancelLogin).await;
            let cancel = server.call("account.login.cancel").await;
            assert_eq!(cancel["params"]["attemptId"], "owned");
            expect_login(&mut peer, Some(-32800)).await;
            match event {
                Completed => server.ok(&cancel, json!({})),
                StatusError => server.reject(&cancel, "attempt not found"),
                Deadline => tokio::time::advance(Duration::from_secs(3)).await,
                _ => unreachable!(),
            }
            interrupt(&mut peer, &mut server, Disconnect).await;
            peer.finish().await;
            assert!(server.native.try_recv().is_err());
        }
    }
}
