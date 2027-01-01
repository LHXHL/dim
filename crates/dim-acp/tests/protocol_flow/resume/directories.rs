use super::*;

const SET: &str = "session.additional_directories.set";

struct Reopen {
    h: Harness,
    c: Controls,
    v2: bool,
    dir: tempfile::TempDir,
}

impl Reopen {
    async fn start(v2: bool, listed: bool) -> Self {
        let (mut h, c) = start_with(Daemon::Directories, v2, 65536, String::new()).await;
        let init = if v2 {
            json!({"protocolVersion":2,"info":{"name":"test","version":"1"}})
        } else {
            json!({"protocolVersion":1,"clientCapabilities":{}})
        };
        assert!(h.initialize(1, init).await["result"].is_object());
        let mut client = Self {
            h,
            c,
            v2,
            dir: tempfile::tempdir().unwrap(),
        };
        client.open("session", 2, listed).await;
        client
    }

    async fn open(&mut self, id: &str, request: u64, listed: bool) {
        let mut args = json!({"sessionId":id,"cwd":"/tmp","mcpServers":[]});
        if listed {
            args["additionalDirectories"] = json!([self.dir.path()]);
        }
        self.h.request(request, "session/resume", args).await;
        self.attach(id).await;
        let set = self.c.call(SET).await;
        assert_eq!(
            set["params"]["directories"],
            if listed {
                json!([self.dir.path()])
            } else {
                json!([])
            }
        );
        self.c.ok(&set, json!({}));
        if self.v2 {
            self.idle().await;
            self.history().await;
            self.c.directory("main").await;
        }
        assert!(self.h.reply(request).await["result"].is_object());
    }

    async fn idle(&mut self) {
        self.c
            .answer(
                "session.turn.get",
                json!({"branchId":"main","through":8,"turn":null}),
            )
            .await;
    }

    async fn history(&mut self) {
        self.c.answer("session.history", page(8, json!([]))).await;
    }

    async fn attach(&mut self, id: &str) {
        let call = self.c.call("session.attach").await;
        assert_eq!(call["params"]["sessionId"], id);
        assert!(call["params"].get("additionalDirectories").is_none());
        self.c.ok(&call, json!({"sequence":8}));
        self.c.directory("main").await;
        if !self.v2 {
            self.history().await;
            self.idle().await;
        }
    }

    async fn reconnect(&mut self, instance: &str) {
        self.c.frames.send(json!(instance)).unwrap();
        assert_eq!(self.c.next_method().await, "reconnected");
    }

    async fn recovered(&mut self, warning: bool) {
        self.attach("session").await;
        if self.v2 {
            self.history().await;
            if warning {
                self.warning().await;
            }
        }
        self.available().await;
    }

    async fn available(&mut self) {
        loop {
            self.h.request(11, "session/list", json!({})).await;
            loop {
                let frame = self.h.frame();
                tokio::pin!(frame);
                let frame = tokio::select! {
                    result = &mut frame => result,
                    call = self.c.call("session.list") => {
                        self.c.ok(&call,json!([]));
                        frame.await
                    }
                };
                if frame["id"] == 11 {
                    if frame["result"].is_object() {
                        return;
                    }
                    assert_eq!(
                        frame["error"]["data"]["code"], "daemon_unavailable",
                        "{frame}"
                    );
                    break;
                }
                assert_ne!(
                    frame["params"]["update"]["sessionUpdate"], "notice",
                    "unexpected warning: {frame}"
                );
            }
        }
    }

    async fn warning(&mut self) {
        loop {
            let frame = self.h.frame().await;
            let update = &frame["params"]["update"];
            if update["sessionUpdate"] == "notice" {
                assert_eq!(update["severity"], "warning");
                assert!(
                    update["title"]
                        .as_str()
                        .unwrap()
                        .contains("Additional directories")
                );
                return;
            }
            assert_eq!(frame["method"], "session/update", "{frame}");
        }
    }
}

#[tokio::test]
async fn additional_directories_closed_session_does_not_block_other_sessions() {
    for (v2, notice, code) in [
        (false, true, "session_closed"),
        (false, false, "session_closed"),
        (true, false, "session_closed"),
        (false, false, "session_not_found"),
        (true, false, "session_not_found"),
    ] {
        let mut r = Reopen::start(v2, true).await;
        r.reconnect("new").await;
        let attach = r.c.call("session.attach").await;
        if notice {
            r.c.frames
                .send(json!({"jsonrpc":"2.0","method":"session.closed",
                "params":{"sessionId":"session"}}))
                .unwrap();
        }
        r.c.reject(&attach, code);
        r.available().await;
        r.h.unkeyed(3, "closed").await;
        assert_eq!(r.h.answer(3).await["error"]["code"], -32002);
        r.open("other", 4, false).await;
        r.h.finish().await;
    }
}

#[tokio::test]
async fn additional_directories_reconnect_never_writes_and_warns_only_once_after_restart() {
    for v2 in [false, true] {
        for listed in [false, true] {
            let mut r = Reopen::start(v2, listed).await;
            r.reconnect("fixture").await;
            r.recovered(false).await;
            r.reconnect("restart").await;
            r.c.call("session.attach").await;
            r.reconnect("restart").await;
            r.recovered(listed).await;
            r.reconnect("next").await;
            r.recovered(false).await;
            r.h.finish().await;
        }
    }
}

#[tokio::test]
async fn additional_directories_reopen_after_warning_and_successful_clear_disarms_it() {
    let mut r = Reopen::start(true, true).await;
    r.reconnect("restart").await;
    r.attach("session").await;
    let history = r.c.call("session.history").await;
    r.h.barrier(&mut r.c, 10).await;
    r.c.ok(&history, page(8, json!([])));
    r.warning().await;
    for (request, listed) in [(3, true), (4, true), (5, false)] {
        let directories = if listed {
            json!([r.dir.path()])
        } else {
            json!([])
        };
        r.h.request(
            request,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp","additionalDirectories":directories}),
        )
        .await;
        r.attach("session").await;
        let set = r.c.call(SET).await;
        assert_eq!(set["params"]["directories"], directories);
        r.c.ok(&set, json!({}));
        assert!(r.h.reply(request).await["result"].is_object());
        if request == 3 {
            r.reconnect("rearmed").await;
            r.recovered(true).await;
        }
    }
    r.reconnect("again").await;
    r.recovered(false).await;
    r.h.finish().await;
}

#[tokio::test]
async fn additional_directories_slow_handshake_and_large_history_have_the_same_requests() {
    for v2 in [false, true] {
        for listed in [false, true] {
            let mut r = Reopen::start(v2, listed).await;
            r.reconnect("slow-hello").await;
            let attach = r.c.call("session.attach").await;
            assert!(attach["params"].get("additionalDirectories").is_none());
            if v2 {
                r.h.request(3, "session/list", json!({})).await;
                r.c.answer("session.list", json!([{"sessionId":"other","cwd":"/tmp"}]))
                    .await;
                let list = r.h.reply(3).await;
                assert_eq!(
                    list["result"]["sessions"][0]["sessionId"], "other",
                    "{list}"
                );
            } else {
                for method in ["session/list", "session/prompt"] {
                    let args = if method == "session/list" {
                        json!({})
                    } else {
                        json!({"sessionId":"other","prompt":[{"type":"text","text":"hello"}]})
                    };
                    r.h.request(3, method, args).await;
                    assert_eq!(
                        r.h.reply(3).await["error"]["data"]["code"],
                        "daemon_unavailable"
                    );
                }
            }
            r.c.ok(&attach, json!({"sequence":8}));
            r.c.directory("main").await;
            let history = r.c.call("session.history").await;
            for n in 1..=64 {
                r.c.frames.send(json!({"jsonrpc":"2.0","method":"session.model.progress","params":{
                    "sessionId":"session","branchId":"main","requestId":"r","text":"x".repeat(n),
                    "textOffset":0,"thinking":"","thinkingOffset":0
                }})).unwrap();
            }
            tokio::time::pause();
            tokio::time::advance(Duration::from_millis(2700)).await;
            tokio::time::resume();
            let sequence = if v2 { 9 } else { 8 };
            let mut event = message("large", sequence);
            event["data"]["user"]["content"][0]["text"] = json!("x".repeat(128 * 1024));
            let mut page = page(sequence, json!([event]));
            if !v2 {
                page["nextBefore"] = json!(1);
            }
            r.c.ok(&history, page);
            if !v2 {
                r.idle().await;
            } else if listed {
                r.warning().await;
            }
            r.available().await;
            r.h.finish().await;
        }
    }
}

#[tokio::test]
async fn additional_directories_busy_on_explicit_reopen_is_reported_without_retry() {
    for v2 in [false, true] {
        let mut r = Reopen::start(v2, true).await;
        r.h.request(
            3,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp","mcpServers":[]}),
        )
        .await;
        r.attach("session").await;
        let set = r.c.call(SET).await;
        r.c.reject(&set, "connection_busy");
        assert_eq!(
            r.h.reply(3).await["error"]["data"]["nativeAppError"],
            "connection_busy"
        );
        r.reconnect("fixture").await;
        r.recovered(false).await;
        r.h.finish().await;
    }
}

#[tokio::test]
async fn additional_directories_cancel_disconnect_and_rejection_never_replay_a_clear() {
    for v2 in [true, false] {
        for outcome in ["cancel", "disconnect", "reject"] {
            let mut r = Reopen::start(v2, true).await;
            r.h.request(
                3,
                "session/resume",
                json!({"sessionId":"session","cwd":"/tmp","mcpServers":[]}),
            )
            .await;
            r.attach("session").await;
            let clear = r.c.call(SET).await;
            assert_eq!(clear["params"]["directories"], json!([]));
            match outcome {
                "cancel" => {
                    r.h.cancel_request(3).await;
                    assert_eq!(r.h.reply(3).await["error"]["code"], -32800);
                    r.c.ok(&clear, json!({}));
                }
                "reject" => {
                    r.c.reject(&clear, "service_reloading");
                    assert_eq!(
                        r.h.reply(3).await["error"]["data"]["nativeAppError"],
                        "service_reloading"
                    );
                }
                _ => {}
            }
            r.reconnect("restart").await;
            if outcome == "disconnect" {
                assert_eq!(
                    r.h.reply(3).await["error"]["data"]["code"],
                    "daemon_unavailable"
                );
            }
            r.recovered(true).await;
            r.h.finish().await;
        }
    }
}

#[tokio::test]
async fn additional_directories_deleted_or_unsupported_do_not_block_recovery() {
    for v2 in [false, true] {
        for instance in ["without-directories", "restart"] {
            let mut r = Reopen::start(v2, true).await;
            if instance == "restart" {
                std::fs::remove_dir(r.dir.path()).unwrap();
                assert!(!r.dir.path().exists());
            }
            r.reconnect(instance).await;
            let attach = r.c.call("session.attach").await;
            if v2 {
                r.h.unkeyed(3, "queued").await;
            }
            r.c.ok(&attach, json!({"sequence":8}));
            r.c.directory("main").await;
            r.history().await;
            if v2 {
                r.warning().await;
                let submit = r.c.call("session.submit").await;
                r.c.ok(
                    &submit,
                    receipt("main", input(&submit, "one", 9), "released"),
                );
                assert_eq!(r.h.answer(3).await["result"]["messageId"], "one");
                r.c.event("main", terminal("one", 10, "applied"));
            } else {
                r.idle().await;
            }
            r.available().await;
            r.reconnect("again").await;
            r.recovered(false).await;
            r.h.finish().await;
        }
    }
}

#[tokio::test]
async fn additional_directories_default_change_during_load() {
    reopen_during_default_change("session/load").await;
}

#[tokio::test]
async fn additional_directories_default_change_during_resume() {
    reopen_during_default_change("session/resume").await;
}

async fn reopen_during_default_change(method: &str) {
    for prompt in [true, false] {
        let mut r = Reopen::start(false, false).await;
        let mut args = json!({"sessionId":"session","cwd":"/tmp","mcpServers":[]});
        if prompt {
            args["systemPrompt"] =
                json!({"mode":"append","content":[{"type":"text","text":"Updated"}]});
        }
        r.h.request(3, method, args).await;
        r.c.answer("session.attach", json!({"sequence":8})).await;
        r.c.directory("main").await;
        if prompt {
            r.c.answer(
                "session.host_config.get",
                json!({"version":0,"appendSystemPrompt":"old"}),
            )
            .await;
        }
        let history = r.c.call("session.history").await;
        r.c.event("main", changed("child", 9));
        r.c.ok(&history, page(8, json!([])));
        r.idle().await;
        if prompt {
            let result = r.h.reply(3).await;
            assert_eq!(result["error"]["data"]["code"], "session_busy", "{result}");
        } else {
            let set = tokio::select! {
                reply = r.h.reply(3) => panic!("{method} failed before clearing directories: {reply}"),
                set = r.c.call(SET) => set,
            };
            assert_eq!(set["params"]["directories"], json!([]));
            r.c.ok(&set, json!({}));
            let result = r.h.reply(3).await;
            assert!(result["result"].is_object(), "{method} {result}");
        }
        r.h.finish().await;
    }
}

#[tokio::test]
async fn additional_directories_restart_survives_a_stale_recovery() {
    for instance in ["fixture", "replacement"] {
        let mut r = Reopen::start(true, true).await;
        r.c.event("main", compacting(10));
        assert_eq!(
            update(&mut r.h, "compaction_update").await["status"],
            "in_progress"
        );
        assert_eq!(update(&mut r.h, "state_update").await["state"], "running");
        let (paused, release) =
            dim_acp::lookup_gate::install("omit-text-progress:stale-restore".into());
        r.c.frames
            .send(
                json!({"jsonrpc":"2.0","method":"session.model.progress","params":{
                    "sessionId":"stale-restore","branchId":"main","requestId":"r","text":"x",
                    "textOffset":0,"thinking":"","thinkingOffset":0
                }}),
            )
            .unwrap();
        timeout_at(r.c.deadline, paused).await.unwrap().unwrap();
        r.reconnect(instance).await;
        r.reconnect(instance).await;
        release.send(()).unwrap();
        r.c.answer("session.attach", json!({"sequence":10})).await;
        r.c.directory("main").await;
        let read = r.c.call("session.history").await;
        mark_history_end("session");
        r.c.ok(&read, page(10, json!([])));
        let updates = r.h.updates_before_history_end().await;
        assert!(
            !updates.iter().any(|u| u["sessionUpdate"] == "notice"),
            "{updates:?}"
        );
        let ended = updates
            .iter()
            .find(|u| u["sessionUpdate"] == "compaction_update");
        if instance == "replacement" {
            assert_eq!(
                ended.map(|u| &u["error"]),
                Some(&json!("Cancelled: App Server restarted")),
                "{updates:?}"
            );
            r.warning().await;
        } else {
            assert!(ended.is_none(), "{updates:?}");
            r.c.event("main", compacted(11, 10, "completed"));
            assert_eq!(
                update(&mut r.h, "compaction_update").await["status"],
                "completed"
            );
        }
        r.available().await;
        r.h.finish().await;
    }
}
