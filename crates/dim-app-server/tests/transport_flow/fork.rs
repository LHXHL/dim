use super::deletion::{Store, eventually, session, turn};
use super::*;
use dim_agent_capabilities::context::methods::ContextMethodsPlugin;
use dim_agent_capabilities::context::model::window_facts;
use dim_agent_capabilities::defaults::adapters::{DefaultPrepareModelPlugin, EchoModel};
use dim_agent_capabilities::history::{HistoryRenderer, summary_message};
use dim_agent_capabilities::host::{
    CompactionInput, CompactionStrategy, CompactionStrategyHost, ContextModel, ContextModelHost,
    HostFuture, IdentityContext, LoadPrompt, ModelHost, PrepareContextHost, ResolveContextModel,
    StrategyDiagnostics, StrategyOutcome,
};
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::testing::{branch_events, chain_events};
use dim_agent_runtime::{ConfigureUpdate, PromptSourceTarget, Session};
use dim_agent_types::{
    AgentEvent, CompactionStrategyRecord, JsonObject, ModelSelection, PromptEntry,
};

const WORK: [&str; 6] = [
    "turn/start",
    "step/model-start",
    "model/call",
    "step/tool-call",
    "exec/started",
    "collaboration/request",
];

async fn branch(client: &mut Client, session: &str, at: u64, prompt: &str) -> String {
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":session,"parentBranchId":"main","at":at,"prompt":prompt}),
        )
        .await;
    assert_ok(&created);
    created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned()
}
async fn fork(client: &mut Client, session: &str, at: u64) -> Value {
    let request = client
        .send("session.fork", json!({"sessionId":session,"at":at}))
        .await;
    client.response_with_timeout(request, FLOW_GUARD).await
}
fn forked(reply: &Value) -> String {
    assert_ok(reply);
    reply["result"]["sessionId"].as_str().unwrap().to_owned()
}
async fn history(session: &Session, branch: &str) -> Vec<Arc<AgentEvent>> {
    chain_events(session, branch, ..).await.unwrap()
}
async fn line_events(client: &mut Client, session: &str, branch: &str) -> Vec<Value> {
    let page = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":branch,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&page);
    page["result"]["events"].as_array().unwrap().clone()
}
fn line_end(events: &[Value]) -> dim_agent_types::BranchEndData {
    let end = events
        .iter()
        .find(|event| event["type"] == "branch" && event["name"] == "end")
        .unwrap_or_else(|| panic!("the line holds its end: {events:?}"));
    serde_json::from_value(end["data"].clone()).expect("a stored end")
}
fn end_sequence(events: &[Value]) -> Value {
    events
        .iter()
        .find(|event| event["type"] == "branch" && event["name"] == "end")
        .unwrap_or_else(|| panic!("the line holds its end: {events:?}"))["sequence"]
        .clone()
}
fn keys(events: &[Arc<AgentEvent>]) -> Vec<&str> {
    events.iter().map(|event| event.kind.key()).collect()
}
fn copied_keys(events: &[Arc<AgentEvent>]) -> Vec<&str> {
    let marker = events
        .iter()
        .position(|event| matches!(&event.kind, EventKind::SessionForked(_)))
        .expect("the fork record");
    keys(&events[..=marker])
}
fn failed_creations(events: &[Arc<AgentEvent>]) -> Vec<String> {
    let mut branches: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::BranchCreateFailed(data) => Some(match data {
                dim_agent_types::BranchCreateFailedData::Failed { branch, .. }
                | dim_agent_types::BranchCreateFailedData::Cancelled { branch, .. } => {
                    branch.clone()
                }
            }),
            _ => None,
        })
        .collect();
    branches.sort();
    branches
}
fn count(store: &Store, sql: &str, params: impl rusqlite::Params) -> i64 {
    store
        .connection()
        .query_row(sql, params, |row| row.get(0))
        .unwrap()
}
fn error(reply: &Value) -> (String, String) {
    (
        reply["error"]["data"]["appError"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        reply["error"]["message"]
            .as_str()
            .unwrap_or_else(|| panic!("expected an error reply: {reply}"))
            .to_owned(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_copies_main_through_a_rest_point_and_starts_nothing() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.fork"))
    );
    let mut params = create(json!(["wait", "branch"]));
    params["interactive"] = json!(false);
    let sid = forked(&client.rpc("session.create", params).await);
    turn(&mut client, &sid, "first").await;
    let source = agent.get_session(&sid).unwrap();

    let head = source.sequence("main").unwrap();
    let done = branch(&mut client, &sid, head, "tool:wait {\"millis\":400}").await;
    let running = branch(&mut client, &sid, head, "tool:wait {\"millis\":60000}").await;
    let steered = branch(&mut client, &sid, head, "hello").await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":steered}))
            .await,
    );
    tokio::time::timeout(FLOW_GUARD, async {
        while !keys(&history(&source, &running).await).contains(&"step/tool-call") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the running child starts its tool before the fork");
    let at = source.sequence("main").unwrap();
    let after = branch(&mut client, &sid, at, "hello").await;
    assert_ok(&client.rpc("session.submit", json!({"sessionId":sid,"branchId":steered,"text":"steer after the cut","mode":"steer"})).await);

    let reply = fork(&mut client, &sid, at).await;
    let fid = forked(&reply);
    assert_eq!(
        store
            .connection()
            .query_row(
                "SELECT preview FROM session_catalog WHERE session_id=?1",
                [&fid],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "first"
    );
    let children = vec![done.clone(), running.clone(), steered.clone()];
    let fork = agent.get_session(&fid).unwrap();
    let reply_sequence = reply["result"]["sequence"].as_u64().unwrap();
    assert!(
        (at + 2..=fork.sequence("main").unwrap()).contains(&reply_sequence),
        "the reply names the fork's main head when it is read: {reply_sequence}"
    );
    let copied = history(&fork, "main").await;
    let prefix = chain_events(&source, "main", ..=at).await.unwrap();
    let encode = |events: &[Arc<AgentEvent>]| -> Vec<Value> {
        events
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect()
    };
    assert_eq!(encode(&copied[..at as usize]), encode(&prefix));

    let rows = |sql: &str| count(&store, sql, [&fid, &sid]);
    assert_eq!(
        rows(
            "SELECT COUNT(*) FROM timeline_events f JOIN timeline_events s ON s.session_id=?2 \
             AND s.branch_id='main' AND s.sequence=f.sequence WHERE f.session_id=?1 \
             AND f.body=s.body AND f.kind=s.kind AND f.last_sequence=s.last_sequence \
             AND f.event_id IS s.event_id"
        ),
        count(
            &store,
            "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 AND branch_id='main' AND sequence<=?2",
            rusqlite::params![sid, at as i64],
        )
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 AND branch_id<>'main'",
            [&fid]
        ),
        children.len() as i64,
        "a copied line holds its end and nothing of its work"
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 AND branch_id<>'main' \
             AND kind='branch/end'",
            [&fid]
        ),
        children.len() as i64
    );
    assert_eq!(
        rows(
            "SELECT COUNT(*) FROM timeline_content c WHERE c.session_id=?1 AND ?2<>'' AND NOT EXISTS \
             (SELECT 1 FROM timeline_events e WHERE e.session_id=?1 AND instr(e.body, lower(hex(c.hash))) > 0) AND NOT EXISTS \
             (SELECT 1 FROM timeline_content n WHERE n.session_id=?1 AND n.kind='node' AND instr(coalesce(n.refs,n.body), lower(hex(c.hash))) > 0)"
        ),
        0,
        "every copied content row is referenced by a copied event or is the parent of a copied node"
    );
    assert_eq!(
        rows(
            "SELECT COUNT(*) FROM timeline_content f WHERE f.session_id=?1 AND NOT EXISTS \
             (SELECT 1 FROM timeline_content s WHERE s.session_id=?2 AND s.hash=f.hash AND s.body=f.body)"
        ),
        0
    );
    assert!(
        rows("SELECT COUNT(*) FROM timeline_content WHERE session_id=?1 AND ?2<>''")
            < rows("SELECT COUNT(*) FROM timeline_content WHERE session_id=?2 AND ?1<>''"),
        "the children's requests are not copied"
    );
    let configs: Vec<String> = store
        .connection()
        .prepare("SELECT config FROM agent_sessions WHERE session_id IN (?1, ?2)")
        .unwrap()
        .query_map([&fid, &sid], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(configs.len(), 2);
    assert_eq!(configs[0], configs[1]);
    assert!(
        configs[0].contains("\"interactive\":false"),
        "{}",
        configs[0]
    );
    assert_eq!(
        rows(
            "SELECT COUNT(*) FROM session_owners f JOIN session_owners s ON s.session_id=?2 \
             AND s.agent_id=f.agent_id AND s.protocol_version=f.protocol_version WHERE f.session_id=?1"
        ),
        1
    );

    eventually("the finishing child ends", || {
        source.state(&done).is_ok_and(|state| !state.running)
    })
    .await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":steered}))
            .await,
    );
    assert!(history(&source, &steered).await.iter().any(|event| {
        matches!(&event.kind, EventKind::InputMessage(data)
            if data.user.as_ref().is_some_and(|user| matches!(&user.content[..],
                [dim_agent_types::ContentBlock::Text { text }] if text == "steer after the cut")))
    }));
    assert!(source.state(&running).unwrap().running);
    turn(&mut client, &fid, "in the fork").await;
    let settled = history(&fork, "main").await;
    let tail = &settled[at as usize..];
    assert_eq!(tail[0].kind.key(), "session/forked");
    let own = tail
        .iter()
        .position(
            |event| matches!(&event.kind, EventKind::InputMessage(data) if data.user.is_some()),
        )
        .expect("the fork's own input");
    let opening = &tail[..own];
    assert_eq!(
        opening
            .iter()
            .filter(|event| matches!(event.kind, EventKind::BranchResume(_)))
            .count(),
        1
    );
    assert_eq!(
        failed_creations(opening),
        Vec::<String>::new(),
        "{:?}",
        keys(opening)
    );
    let mut ends: Vec<&str> = opening
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::BranchEnded(data) => Some(data.branch.as_str()),
            _ => None,
        })
        .collect();
    ends.sort();
    let mut named: Vec<&str> = children.iter().map(String::as_str).collect();
    named.sort();
    assert_eq!(ends, named, "{:?}", keys(opening));
    for event in opening {
        if let EventKind::BranchEnded(data) = &event.kind {
            assert_eq!(
                data.source,
                dim_agent_types::BranchSource::Host {
                    operation_id: "session.fork".into()
                },
                "the fork's own end names its operation"
            );
        }
    }
    assert_eq!(
        opening
            .iter()
            .filter(|event| {
                !matches!(&event.kind, EventKind::InputMessage(data) if data.user.is_none())
                    && !matches!(event.kind, EventKind::InputApplied(_))
                    && !matches!(
                        event.kind.key(),
                        "input-queue/node" | "input-queue/recovered" | "prompt-state/recovered"
                    )
            })
            .count(),
        2 + children.len(),
        "the fork only initializes state and ends the lines it copied: {:?}",
        keys(opening)
    );
    assert!(
        !keys(opening).iter().any(|key| WORK.contains(key)),
        "the fork starts nothing: {:?}",
        keys(opening)
    );
    assert_eq!(fork.branches().len(), 1, "only main is active in the fork");
    let directories: Vec<(String, i64)> = store
        .connection()
        .prepare("SELECT branch_id, sequence FROM timeline_branches WHERE session_id=?1 ORDER BY branch_id")
        .unwrap()
        .query_map([&fid], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let mut expected: Vec<String> = children.clone();
    expected.push("main".into());
    expected.sort();
    assert_eq!(
        directories
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>(),
        expected,
        "a fork keeps every copied line's directory"
    );
    assert_eq!(
        directories
            .iter()
            .find(|(id, _)| id == "main")
            .expect("main's directory row")
            .1,
        fork.sequence("main").unwrap() as i64
    );
    assert!(
        directories
            .iter()
            .filter(|(id, _)| id != "main")
            .all(|(_, head)| *head == 1),
        "a copied line holds only its end: {directories:?}"
    );
    assert!(!directories.iter().any(|(id, _)| *id == after));
    let listed = client
        .rpc("session.branches", json!({"sessionId":fid}))
        .await;
    assert_ok(&listed);
    let rows = listed["result"]["branches"].as_array().unwrap();
    for child in &children {
        let row = rows
            .iter()
            .find(|row| row["branchId"] == child.as_str())
            .unwrap_or_else(|| panic!("{child} is listed: {listed}"));
        assert_eq!(row["state"], "ended", "the fork ends the copied line");
        let end = line_end(&line_events(&mut client, &fid, child).await);
        assert_eq!(
            end.source,
            dim_agent_types::BranchSource::Host {
                operation_id: "session.fork".into()
            }
        );
        assert_eq!(end.final_message, None);
        assert_eq!(
            row["endEvent"],
            end_sequence(&line_events(&mut client, &fid, child).await)
        );
        assert!(
            fork.state(child).is_err(),
            "{child} is not an open line of the fork"
        );
    }

    drop((client, fork, source, agent));
    server.shutdown();
    server.join().await.unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":fid})).await);
    let fork = agent.get_session(&fid).unwrap();
    turn(&mut client, &fid, "after the reload").await;
    let reloaded = history(&fork, "main").await;
    assert_eq!(
        failed_creations(&reloaded),
        Vec::<String>::new(),
        "a reload records no creation failure"
    );
    for child in &children {
        assert_eq!(
            line_events(&mut client, &fid, child).await.len(),
            1,
            "a reload writes no second end for {child}"
        );
    }
    assert_eq!(
        reloaded
            .iter()
            .filter(|event| matches!(&event.kind, EventKind::BranchEnded(_)))
            .count(),
        children.len(),
        "a reload repeats no end on main"
    );
    let resumed = reloaded
        .iter()
        .rposition(|event| matches!(event.kind, EventKind::BranchResume(_)))
        .expect("the reload resumes the fork's main");
    let input = reloaded
        .iter()
        .rposition(
            |event| matches!(&event.kind, EventKind::InputMessage(data) if data.user.is_some()),
        )
        .expect("the fork's own input");
    assert!(
        !keys(&reloaded[resumed..input])
            .iter()
            .any(|key| WORK.contains(key)),
        "the reload starts nothing: {:?}",
        keys(&reloaded[resumed..input])
    );
    assert!(
        keys(&reloaded).contains(&"turn/start"),
        "the fork runs the turn a client sends it"
    );
    drop((client, fork, agent));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_ends_the_child_branches_that_were_open_at_its_cut() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut params = create(json!(["wait", "branch"]));
    params["interactive"] = json!(false);
    let sid = forked(&client.rpc("session.create", params).await);
    turn(&mut client, &sid, "first").await;
    let source = agent.get_session(&sid).unwrap();
    let head = source.sequence("main").unwrap();
    let open = branch(&mut client, &sid, head, "tool:wait {\"millis\":1}").await;
    let ended = branch(&mut client, &sid, head, "tool:wait {\"millis\":1}").await;
    for line in [&open, &ended] {
        assert_ok(
            &client
                .rpc("session.idle", json!({"sessionId":sid,"branchId":line}))
                .await,
        );
        assert!(!history(&source, line).await.is_empty(), "{line} ran");
    }
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":sid,"branchId":ended}),
            )
            .await,
    );
    tokio::time::timeout(FLOW_GUARD, async {
        while !history(&source, "main").await.iter().any(
            |event| matches!(&event.kind, EventKind::BranchEnded(data) if data.branch == ended),
        ) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the tree records the ended line on main");
    let recorded = ended_source(&history(&source, "main").await, &ended);
    let at = source.sequence("main").unwrap();

    let fid = forked(&fork(&mut client, &sid, at).await);
    let fork = agent.get_session(&fid).unwrap();
    turn(&mut client, &fid, "in the fork").await;
    let copied = history(&fork, "main").await;
    assert_eq!(
        failed_creations(&copied),
        Vec::<String>::new(),
        "opening a fork records no creation failure: {:?}",
        keys(&copied)
    );
    let opening = &copied[at as usize..];
    assert_eq!(opening[0].kind.key(), "session/forked");
    assert_eq!(
        ended_source(opening, &open),
        dim_agent_types::BranchSource::Host {
            operation_id: "session.fork".into()
        }
    );
    assert_eq!(ended_source(&copied, &ended), recorded);
    let own = line_events(&mut client, &fid, &open).await;
    assert_eq!(own.len(), 1, "the copied line holds its end: {own:?}");
    let data = line_end(&own);
    assert_eq!(
        data.source,
        dim_agent_types::BranchSource::Host {
            operation_id: "session.fork".into()
        }
    );
    assert_eq!(data.final_message, None, "a fork owes no final message");
    assert!(
        line_events(&mut client, &fid, &ended).await.is_empty(),
        "the line that was over has no events in the fork"
    );
    let listed = client
        .rpc("session.branches", json!({"sessionId":fid}))
        .await;
    assert_ok(&listed);
    let row = |line: &str| -> Value {
        listed["result"]["branches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["branchId"] == line)
            .cloned()
            .unwrap_or_else(|| panic!("{line} is listed: {listed}"))
    };
    assert_eq!(row(&open)["state"], "ended", "{listed}");
    assert_eq!(row(&ended)["state"], "ended", "{listed}");
    assert_eq!(
        row(&open)["endEvent"],
        end_sequence(&own),
        "the directory names the fork's end: {listed}"
    );
    assert_eq!(
        listed["result"]["branches"].as_array().unwrap().len(),
        3,
        "every copied line is listed: {listed}"
    );

    assert!(
        source.state(&open).is_ok_and(|state| !state.running),
        "the source's line is still open"
    );
    assert!(!keys(&history(&source, &open).await).contains(&"branch/end"));
    let before = history(&source, &open).await.len();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":open,"text":"after the fork"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":open}))
            .await,
    );
    let grown = history(&source, &open).await;
    assert!(grown.len() > before, "the source's line runs its input");
    assert!(!keys(&grown).contains(&"branch/end"));

    drop((client, fork, source, agent));
    server.shutdown();
    server.join().await.unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":fid})).await);
    let fork = agent.get_session(&fid).unwrap();
    turn(&mut client, &fid, "after the reload").await;
    let reloaded = history(&fork, "main").await;
    assert_eq!(
        failed_creations(&reloaded),
        Vec::<String>::new(),
        "a reload records no creation failure"
    );
    assert_eq!(
        line_events(&mut client, &fid, &open).await.len(),
        1,
        "a reload writes no second end"
    );
    assert_eq!(
        reloaded
            .iter()
            .filter(
                |event| matches!(&event.kind, EventKind::BranchEnded(data) if data.branch == open)
            )
            .count(),
        1,
        "a reload repeats no end on main"
    );
    server.shutdown();
    server.join().await.unwrap();
}

fn ended_source(events: &[Arc<AgentEvent>], line: &str) -> dim_agent_types::BranchSource {
    events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::BranchEnded(data) if data.branch == line => Some(data.source.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{line} has an end on main"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_a_fork_keeps_the_ends_it_copied() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut params = create(json!(["wait", "branch"]));
    params["interactive"] = json!(false);
    let sid = forked(&client.rpc("session.create", params).await);
    turn(&mut client, &sid, "first").await;
    let source = agent.get_session(&sid).unwrap();
    let head = source.sequence("main").unwrap();
    let child = branch(&mut client, &sid, head, "tool:wait {\"millis\":1}").await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":child}))
            .await,
    );
    let at = source.sequence("main").unwrap();
    let fid = forked(&fork(&mut client, &sid, at).await);
    let first = agent.get_session(&fid).unwrap();
    turn(&mut client, &fid, "in the fork").await;
    let first_end = history(&first, "main")
        .await
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::BranchEnded(data) if data.branch == child => Some(data.end_event),
            _ => None,
        })
        .expect("the fork ends the copied line");

    let at = first.sequence("main").unwrap();
    let gid = forked(&fork(&mut client, &fid, at).await);
    let second = agent.get_session(&gid).unwrap();
    turn(&mut client, &gid, "in the fork of the fork").await;
    let copied = history(&second, "main").await;
    assert_eq!(
        failed_creations(&copied),
        Vec::<String>::new(),
        "a fork of a fork records no creation failure: {:?}",
        keys(&copied)
    );
    let ends: Vec<u64> = copied
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::BranchEnded(data) if data.branch == child => Some(data.end_event),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [first_end], "the copies agree on the end");
    assert!(
        line_events(&mut client, &gid, &child).await.is_empty(),
        "the ended line keeps no events in either fork"
    );
    let listed = client
        .rpc("session.branches", json!({"sessionId":gid}))
        .await;
    assert_ok(&listed);
    let row = listed["result"]["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["branchId"] == child.as_str())
        .cloned()
        .unwrap_or_else(|| panic!("the line is listed: {listed}"));
    assert_eq!(row["state"], "ended", "{listed}");
    assert_eq!(row["endEvent"], first_end, "{listed}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_create_at_a_future_sequence_is_refused() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut params = create(json!(["wait", "branch"]));
    params["interactive"] = json!(false);
    let sid = forked(&client.rpc("session.create", params).await);
    turn(&mut client, &sid, "hello").await;
    let head = agent.get_session(&sid).unwrap().sequence("main").unwrap();
    let branches = |store: &Store| -> i64 {
        store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM timeline_branches WHERE session_id=?1",
                [&sid],
                |row| row.get(0),
            )
            .unwrap()
    };
    let before = branches(&store);
    let refused = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":sid,"parentBranchId":"main","at":head+1,"prompt":"child"}),
        )
        .await;
    let (code, message) = error(&refused);
    assert_eq!(code, "session_invalid_input", "{message}");
    assert!(message.contains("future"), "{message}");
    assert_eq!(
        branches(&store),
        before,
        "a refused creation adds no branch"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_is_refused_unless_the_cut_is_a_rest_point() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = session(&mut client).await;
    turn(&mut client, &sid, "tool:wait {\"millis\":1}").await;
    let source = agent.get_session(&sid).unwrap();
    let events = history(&source, "main").await;
    let head = source.sequence("main").unwrap();
    let sessions = || count(&store, "SELECT COUNT(*) FROM agent_sessions", []);
    let before = sessions();
    let position = |key: &str| {
        events
            .iter()
            .find(|event| event.kind.key() == key)
            .unwrap()
            .sequence
    };
    for (at, cause) in [
        (head + 1, "future"),
        (position("step/tool-call"), "without results"),
        (
            events
                .iter()
                .find(|event| matches!(&event.kind, EventKind::InputMessage(data) if data.user.is_some()))
                .unwrap()
                .sequence,
            "an input is waiting to be consumed",
        ),
        (position("turn/start"), "a turn is open"),
    ] {
        let (code, message) = error(&fork(&mut client, &sid, at).await);
        assert_eq!(code, "session_invalid_input", "{at}: {message}");
        assert!(message.contains(cause), "{at}: {message}");
    }
    assert_eq!(
        error(&fork(&mut client, &uuid::Uuid::new_v4().to_string(), 0).await).0,
        "session_closed"
    );
    for params in [
        json!({"sessionId":sid}),
        json!({"sessionId":sid,"at":-1}),
        json!({"sessionId":sid,"at":0,"reviewUnknown":true}),
    ] {
        assert_eq!(
            client.rpc("session.fork", params).await["error"]["code"],
            -32602
        );
    }
    let mut v2 = Client::new_version(&server, false, 2).await;
    assert_eq!(
        error(
            &v2.rpc("session.fork", json!({"sessionId":sid,"at":0}))
                .await
        )
        .0,
        "unknown_method"
    );
    assert_eq!(sessions(), before, "a refused fork creates nothing");

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":"tool:wait {\"millis\":2000}"}),
            )
            .await,
    );
    let held = client
        .rpc(
            "session.submit",
            json!({"sessionId":sid,"branchId":"main","text":"held","mode":"queue"}),
        )
        .await;
    let held = held["result"]["event"]["id"].as_str().unwrap().to_owned();
    let withdrawn = client
        .rpc(
            "session.input.withdraw",
            json!({"sessionId":sid,"branchId":"main","inputId":held}),
        )
        .await;
    assert_eq!(withdrawn["result"]["status"], "deleted", "{withdrawn}");
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    let withdrawn_at = source.sequence("main").unwrap();
    assert!(keys(&history(&source, "main").await).contains(&"input/deleted"));
    let rested = forked(&fork(&mut client, &sid, withdrawn_at).await);
    let rested = agent.get_session(&rested).unwrap();

    let calls = |events: &[Arc<AgentEvent>]| {
        keys(events)
            .into_iter()
            .filter(|key| *key == "step/tool-call")
            .count()
    };
    let before = calls(&history(&source, "main").await);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":"tool:wait {\"millis\":60000}"}),
            )
            .await,
    );
    tokio::time::timeout(FLOW_GUARD, async {
        while calls(&history(&source, "main").await) == before {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the turn runs its tool batch");
    let steer = client
        .rpc(
            "session.submit",
            json!({"sessionId":sid,"branchId":"main","text":"steered","mode":"steer"}),
        )
        .await;
    let steer = steer["result"]["event"]["id"].as_str().unwrap().to_owned();
    let input = |events: &[Arc<AgentEvent>], applied: bool| {
        events.iter().any(|event| match &event.kind {
            EventKind::InputApplied(data) if applied => data.input_id == steer,
            EventKind::InputConsumed(data) if !applied => data.input_id == steer,
            _ => false,
        })
    };
    tokio::time::timeout(FLOW_GUARD, async {
        while !input(&history(&source, "main").await, true) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the steer is applied during the tool batch");
    let main = json!({"sessionId":sid,"branchId":"main"});
    assert_ok(&client.rpc("session.stop", main.clone()).await);
    assert_ok(&client.rpc("session.idle", main).await);
    assert!(
        !input(&history(&source, "main").await, false),
        "the stop left the steer unconsumed"
    );
    let at = source.sequence("main").unwrap();
    let fid = forked(&fork(&mut client, &sid, at).await);
    let stopped = agent.get_session(&fid).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    for (fork, at) in [(&rested, withdrawn_at), (&stopped, at)] {
        let tail = history(fork, "main").await.split_off(at as usize);
        assert!(
            !keys(&tail).iter().any(|key| WORK.contains(key)),
            "{:?}",
            keys(&tail)
        );
    }
    turn(&mut client, &fid, "in the fork").await;
    assert!(
        input(&history(&stopped, "main").await, false),
        "the steer joins the fork's next request"
    );

    let fid = forked(&fork(&mut client, &sid, 0).await);
    let empty = history(&agent.get_session(&fid).unwrap(), "main").await;
    assert_eq!(empty[0].kind.key(), "branch/start");
    assert!(!keys(&empty).iter().any(|key| WORK.contains(key)));
    drop((client, v2, source, rested, stopped, agent));
    server.shutdown();
    server.join().await.unwrap();

    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let features = client.features.as_array().unwrap();
    assert!(features.contains(&json!("session.delete")));
    assert!(!features.contains(&json!("session.fork")));
    let sid = session(&mut client).await;
    assert_eq!(error(&fork(&mut client, &sid, 0).await).0, "unknown_method");
    assert_ok(&client.rpc("session.delete", json!({"sessionId":sid})).await);
    assert!(server.agent().unwrap().get_session(&sid).is_none());
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fork_checks_rest_points_without_scanning_completed_history() {
    use dim_agent_runtime::{Timeline, TimelineKey};
    use dim_agent_types::{
        BranchResumeData, EventDraft, ExecEndedData, ExecStartedData, ExecStatus, ExtensionEvent,
        InputAppliedData, InputBlock, InputConsumedData, InputDeletedData, InputHandover,
        InputMessageData, InputMode, ToolResult, TurnEndData, TurnStartData,
    };
    use dim_app_server::storage::{SessionStore, SqliteStorage, SqliteTimelineStore};

    let started_task = |id: &str| {
        EventKind::ExecStarted(ExecStartedData {
            turn_id: id.into(),
            request_id: id.into(),
            call_id: id.into(),
            task_id: id.into(),
            description: "completed fixture".into(),
            title: None,
            output_path: String::new(),
            env: None,
        })
    };
    let ended_task = |id: &str| {
        EventKind::ExecEnded(ExecEndedData {
            task_id: id.into(),
            status: ExecStatus::Completed,
            result: ToolResult::text("done"),
        })
    };
    let wake = |id: &str, ended: &str| {
        let mut draft = EventDraft::from(EventKind::InputMessage(InputMessageData::text(
            "done",
            Some(InputMode::Steer),
        )))
        .with_id(id);
        draft.tags = Some(vec![format!("exec-wake-result:{ended}")]);
        draft
    };
    let mut costs = Vec::new();
    for (noise, turns) in [(64, 1), (16_384, 1), (64, 2_050)] {
        let store = Store::new();
        let (server, _) = launch_with_agent(Arc::new(MockTools), store.config()).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let sid = session(&mut client).await;
        turn(&mut client, &sid, "ready").await;
        drop(client);
        server.shutdown();
        server.join().await.unwrap();

        let database = SqliteStorage::open(store.database()).unwrap();
        let native = SqliteTimelineStore::new(database.clone());
        let timeline = Timeline::restore(
            rutis::Ctx::root().unwrap(),
            TimelineKey {
                session_id: sid.clone(),
                branch_id: "main".into(),
            },
            vec![],
            native.clone(),
        )
        .await
        .unwrap();
        timeline
            .append(EventKind::BranchResume(BranchResumeData {}).into())
            .unwrap();
        timeline
            .append(started_task("pending-task").into())
            .unwrap();
        let pending = timeline
            .append(
                EventKind::InputMessage(InputMessageData {
                    mode: Some(InputMode::Queue),
                    handover: (turns > 1).then(|| InputHandover {
                        turn_id: "pending-handover".into(),
                        request_id: "pending-handover".into(),
                    }),
                    blocks: vec![InputBlock::Raw {
                        text: "withdrawn after the historical cut".into(),
                        key: None,
                        retire: false,
                    }],
                    ..Default::default()
                })
                .into(),
            )
            .unwrap();
        let mut facts = (0..noise)
            .map(|index| {
                EventDraft::from(EventKind::Extension(
                    ExtensionEvent::new("fork-probe", "noise", json!({"index":index})).unwrap(),
                ))
            })
            .collect::<Vec<_>>();
        for index in 0..turns {
            let id = format!("completed-{index}");
            let ended = format!("ended-{index}");
            let wake_id = format!("wake-{index}");
            facts.extend([
                EventDraft::from(EventKind::InputMessage(InputMessageData::text(
                    "completed",
                    Some(InputMode::Queue),
                )))
                .with_id(&id),
                EventKind::InputApplied(InputAppliedData {
                    input_id: id.clone(),
                    mode: Some(InputMode::Queue),
                })
                .into(),
                EventKind::InputConsumed(InputConsumedData {
                    input_id: id.clone(),
                })
                .into(),
                EventKind::TurnStart(TurnStartData {
                    turn_id: id.clone(),
                })
                .into(),
                started_task(&id).into(),
                EventDraft::from(ended_task(&id)).with_id(&ended),
                wake(&wake_id, &ended),
                EventKind::InputApplied(InputAppliedData {
                    input_id: wake_id.clone(),
                    mode: Some(InputMode::Steer),
                })
                .into(),
                EventKind::InputConsumed(InputConsumedData { input_id: wake_id }).into(),
                EventKind::TurnEnd(TurnEndData {
                    turn_id: id,
                    outcome: dim_agent_types::TurnOutcome::Completed {
                        reason: "done".into(),
                    },
                })
                .into(),
            ]);
        }
        for batch in facts.chunks(256) {
            timeline.append_batch(batch.to_vec()).unwrap();
        }
        let retained = timeline
            .append(
                EventKind::InputMessage(InputMessageData::text(
                    "retained",
                    Some(InputMode::Append),
                ))
                .into(),
            )
            .unwrap();
        let compaction = serde_json::from_value(json!({
            "through":retained.sequence,"status":"completed","retain_from":retained.id,
            "replacement":[{"role":"user","content":"summary"}],
            "strategy":"summary","diagnostics":{
                "reason":"auto","trigger":"threshold","estimatedInputTokens":1,
                "entriesReplaced":1,"modelCallCount":1,"durationMs":1,"strategy":{"kind":"summary"}
            },"context_baseline":[]
        }))
        .unwrap();
        timeline
            .append(EventKind::ContextCompaction(compaction).into())
            .unwrap();
        let waiting_at = timeline.committed();
        let deleted = timeline
            .append(
                EventKind::InputDeleted(InputDeletedData {
                    input_id: pending.id.clone(),
                })
                .into(),
            )
            .unwrap();
        let ended = timeline.append(ended_task("pending-task").into()).unwrap();
        timeline
            .append_batch(vec![
                wake("pending-wake", &ended.id),
                EventKind::InputApplied(InputAppliedData {
                    input_id: "pending-wake".into(),
                    mode: Some(InputMode::Steer),
                })
                .into(),
                EventKind::InputConsumed(InputConsumedData {
                    input_id: "pending-wake".into(),
                })
                .into(),
            ])
            .unwrap();
        let rested_at = timeline.committed();
        native.close().await.unwrap();
        assert_eq!(timeline.sequence(), rested_at);
        database.close().await.unwrap();
        drop((timeline, native, database));

        let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
        let mut client = Client::new_version(&server, false, 3).await;
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
        assert_ok(
            &client
                .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
                .await,
        );
        let storage = server.service::<SessionStore>().unwrap();
        let mut scenario_costs = Vec::new();
        for (at, cause) in [
            (waiting_at, "an input is waiting to be consumed"),
            (deleted.sequence, "a background task is running"),
            (ended.sequence, "a background task has not woken the branch"),
        ] {
            storage.timeline_diagnostics().record_query_statistics();
            let started = std::time::Instant::now();
            let (code, message) = error(&fork(&mut client, &sid, at).await);
            let elapsed = started.elapsed();
            let statements = storage.timeline_diagnostics().take_query_statistics();
            let steps: i64 = statements.iter().map(|stat| i64::from(stat.vm_steps)).sum();
            assert_eq!(code, "session_invalid_input");
            assert!(message.contains(cause), "{at}: {message}");
            assert!(steps > 0, "the wire check must record native query work");
            scenario_costs.push(steps);
            eprintln!(
                "fork rest-point check: noise={noise}, turns={turns}, cause={cause}, vm_steps={steps}, elapsed={elapsed:?}"
            );
        }
        costs.push(scenario_costs);

        let fid = forked(&fork(&mut client, &sid, rested_at).await);
        let target = agent.get_session(&fid).unwrap();
        let copied = history(&target, "main").await;
        assert_eq!(
            copied
                .iter()
                .filter(|event| event.kind.key() == "fork-probe/noise")
                .count(),
            noise,
            "rest-point queries must not change the store-side copy"
        );
        assert!(
            !copied
                .iter()
                .filter(|event| event.sequence > rested_at)
                .any(|event| WORK.contains(&event.kind.key())),
            "the withdrawn input must not run in the fork"
        );
        drop((target, agent, client));
        server.shutdown();
        server.join().await.unwrap();
    }
    assert!(
        costs.iter().all(|scenario| scenario
            .iter()
            .zip(&costs[0])
            .all(|(steps, baseline)| *steps <= baseline * 2)),
        "completed and irrelevant history must not drive fork validation reads: {costs:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_a_leader_does_not_stop_the_source_member() {
    let store = Store::new();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut config = store.config();
    config
        .session_defaults
        .tools
        .get_or_insert_default()
        .push("hold".into());
    let (server, agent) = launch_with_agent(
        Arc::new(super::collaboration::GateTools::new(gate.clone())),
        config,
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["echo", "wait", "agent", "hold"],
                "permissionPolicy": {"allowedTools": ["echo", "wait", "agent", "hold"]}}),
        )
        .await;
    let lead = forked(&created);
    let agent_id = client.rpc("agent.list", json!({})).await["result"][0]["agentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let request = json!({"action":"request","agentId":agent_id,"prompt":"tool:hold {}"});
    turn(&mut client, &lead, &format!("tool:agent {request}")).await;
    let leader = agent.get_session(&lead).unwrap();
    let events = history(&leader, "main").await;
    let member = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::CollaborationDelivered(data) => match &data.delivery {
                dim_agent_types::CollaborationDelivery::Ok { session_id, .. } => {
                    Some(session_id.clone())
                }
                _ => None,
            },
            _ => None,
        })
        .expect("the request was delivered");
    assert!(
        !keys(&events).contains(&"collaboration/result"),
        "the request is open at the cut"
    );
    let member_session = agent.get_session(&member).unwrap();
    assert!(member_session.state("main").unwrap().running);

    let at = leader.sequence("main").unwrap();
    let fid = forked(&fork(&mut client, &lead, at).await);
    let fork = agent.get_session(&fid).unwrap();
    let mut tail = vec![];
    for _ in 0..500 {
        tail = history(&fork, "main").await.split_off(at as usize);
        if keys(&tail).contains(&"collaboration/result") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let result = tail
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::CollaborationResult(data) => Some(data.clone()),
            _ => None,
        })
        .expect("the fork settles the copied request");
    assert_eq!(result.session_id, member);
    assert!(matches!(
        result.outcome,
        dim_agent_types::CollaborationOutcome::Failed { ref reason } if reason == "capability reloading"
    ));
    assert!(member_session.state("main").unwrap().running);
    assert!(
        !keys(&history(&member_session, "main").await).contains(&"stop/interrupt"),
        "the fork did not stop the source's member"
    );
    gate.add_permits(1);
    let mut reported = false;
    for _ in 0..500 {
        let events = history(&leader, "main").await;
        reported = events.iter().any(|event| {
            matches!(&event.kind, EventKind::CollaborationResult(data)
                if data.session_id == member
                    && data.outcome == dim_agent_types::CollaborationOutcome::Completed)
        });
        if reported {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(reported, "the member's result reaches the source");
    let tail = history(&fork, "main").await.split_off(at as usize);
    assert!(
        !keys(&tail).iter().any(|key| WORK.contains(key)),
        "{:?}",
        keys(&tail)
    );
    assert!(
        !tail
            .iter()
            .any(|event| matches!(&event.kind, EventKind::InputMessage(data) if data.mode == Some(dim_agent_types::InputMode::Steer)))
    );
    drop((client, fork, leader, member_session, agent));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_shares_session_files_and_outlives_its_source() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = session(&mut client).await;
    turn(&mut client, &sid, "first").await;
    let file = store.own_file(&sid);
    let at = agent.get_session(&sid).unwrap().sequence("main").unwrap();
    let fid = forked(&fork(&mut client, &sid, at).await);
    let owners = |file: &str| {
        let mut owners: Vec<String> = store
            .connection()
            .prepare(
                "SELECT session_id FROM session_file_owners WHERE file_id=?1 ORDER BY session_id",
            )
            .unwrap()
            .query_map([file], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        owners.sort();
        owners
    };
    let mut both = vec![sid.clone(), fid.clone()];
    both.sort();
    assert_eq!(owners(&file), both);
    assert_ok(&client.rpc("session.delete", json!({"sessionId":sid})).await);
    assert_eq!(owners(&file), std::slice::from_ref(&fid));
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":fid})).await);
    assert_eq!(
        std::fs::read(store.file(&file).join("paste.txt")).unwrap(),
        b"pasted"
    );
    assert_ok(&client.rpc("session.delete", json!({"sessionId":fid})).await);
    eventually("the last owner's file is swept", || {
        store.file_rows(&file) == 0 && !store.file(&file).exists()
    })
    .await;

    let sid = session(&mut client).await;
    let at = agent.get_session(&sid).unwrap().sequence("main").unwrap();
    assert_ok(&client.rpc("session.delete", json!({"sessionId":sid})).await);
    assert_eq!(
        error(&fork(&mut client, &sid, at).await).0,
        "session_closed"
    );
    for _ in 0..8 {
        let sid = session(&mut client).await;
        turn(&mut client, &sid, "raced").await;
        let file = store.own_file(&sid);
        let at = agent.get_session(&sid).unwrap().sequence("main").unwrap();
        let mut deleter = Client::new_version(&server, false, 3).await;
        let (forked, deleted) = tokio::join!(
            fork(&mut client, &sid, at),
            deleter.rpc("session.delete", json!({"sessionId":sid}))
        );
        assert_ok(&deleted);
        assert!(store.rows(&sid).is_empty());
        match forked["result"]["sessionId"].as_str() {
            Some(fid) => {
                assert_eq!(owners(&file), [fid.to_owned()]);
                assert_eq!(store.file_rows(&file), 1);
            }
            None => {
                assert_eq!(error(&forked).0, "session_closed", "{forked}");
                eventually("the source's file is swept", || store.file_rows(&file) == 0).await;
            }
        }
    }
    drop((client, agent));
    server.shutdown();
    server.join().await.unwrap();
}

pub(super) async fn launch_configured(
    store: &Store,
    work: &std::path::Path,
) -> (RunningServer, dim_agent_runtime::Agent) {
    use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
    use dim_agent_capabilities::{
        model_provider::ModelProviderPlugin, workspace_tools::WorkspaceToolsConfig,
    };
    let models = Arc::new(
        AimuxModels::from_config(
            serde_json::from_value::<ModelConfigFile>(json!({
                "defaultModel":{"providerId":"local","modelId":"alpha"},
                "providers":[{"id":"local","kind":"openai-compatible","baseUrl":"http://127.0.0.1:9/v1",
                    "models":[{"id":"alpha","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":64}},{"id":"beta","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":64}}]}]
            }))
            .unwrap(),
        )
        .unwrap(),
    );
    let mut builder = AgentBuilder::new(AgentConfig {
        model: models.default_model().clone(),
        ..Default::default()
    });
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: store
                .0
                .join(dim_app_server::storage::COMMAND_OUTPUT_DIRECTORY),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let socket_dir = private_temp_dir("ds5c-");
    let server = serve(
        builder,
        ServerConfig {
            target_home: Some(store.0.clone()),
            model_catalog: Some(models.clone()),
            unix_path: Some(socket_dir.path().join("server.sock")),
            file_roots: vec![work.to_path_buf()],
            session_defaults: dim_agent_runtime::SessionConfig {
                cwd: work.to_str().unwrap().into(),
                model: dim_agent_types::ModelSelection {
                    provider_id: "local".into(),
                    model_id: "alpha".into(),
                    capability_snapshot: None,
                    config: None,
                    metadata: None,
                },
                tools: Some(vec!["exec".into()]),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await
    .unwrap();
    hold_temp_dir(socket_dir);
    let agent = server.agent().unwrap();
    (server, agent)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_waits_for_background_work_and_keeps_preset_and_model() {
    let store = Store::new();
    let work = store.0.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let (server, _) = launch_configured(&store, &work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":work,"tools":["exec","branch"],"permissionPolicy":{"preset":"workspace-write","allowedTools":["exec"]}}),
        )
        .await;
    let sid = forked(&created);
    drop(client);
    let socket = server.unix_path.clone().unwrap();
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    let (server, agent) = launch_configured(&store, &work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    let source = agent.get_session(&sid).unwrap();
    assert!(history(&source, "main").await.iter().any(|event| matches!(
        &event.kind,
        EventKind::StopInterrupt(data) if data.scope == dim_agent_types::InterruptScope::Branch
    )));
    let main = json!({"sessionId":sid,"branchId":"main"});
    assert_ok(&client.rpc("session.submit", json!({"sessionId":sid,"branchId":"main","text":"tool:exec {\"command\":\"sleep 1; printf finished\",\"runInBackground\":true,\"timeoutMs\":-1}"})).await);
    let mut events = vec![];
    for _ in 0..1000 {
        events = history(&source, "main").await;
        let keys = keys(&events);
        let ended = keys.iter().position(|key| *key == "exec/ended");
        if ended.is_some_and(|ended| keys[ended..].contains(&"turn/end")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_ok(&client.rpc("session.idle", main.clone()).await);
    assert!(store.output(&sid).exists(), "the command wrote its output");
    let position = |key: &str| {
        events
            .iter()
            .find(|event| event.kind.key() == key)
            .unwrap_or_else(|| panic!("{key} in {:?}", keys(&events)))
            .sequence
    };
    let wake = events
        .iter()
        .find(|event| {
            event
                .tags
                .iter()
                .flatten()
                .any(|tag| tag.starts_with("exec-wake-result:"))
        })
        .unwrap()
        .sequence;
    let first_turn_end = position("turn/end");
    assert!(first_turn_end < position("exec/ended"));
    for (at, cause) in [
        (first_turn_end, "a background task is running"),
        (
            position("exec/ended"),
            "a background task has not woken the branch",
        ),
        (wake, "an input is waiting to be consumed"),
    ] {
        let (code, message) = error(&fork(&mut client, &sid, at).await);
        assert_eq!(code, "session_invalid_input", "{at}: {message}");
        assert!(message.contains(cause), "{at}: {message}");
    }

    let head = source.sequence("main").unwrap();
    let child = branch(
        &mut client,
        &sid,
        head,
        "tool:exec {\"command\":\"sleep 60\",\"runInBackground\":true,\"timeoutMs\":-1}",
    )
    .await;
    tokio::time::timeout(FLOW_GUARD, async {
        while !keys(&branch_events(&source, &child, ..).await.unwrap()).contains(&"exec/started") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the child starts its background task");

    let policy = client.rpc("session.permission.get", main.clone()).await;
    assert_ok(&client.rpc("session.permission.update", json!({"sessionId":sid,"branchId":"main","expectedVersion":policy["result"]["version"],"policy":{"preset":"read-only","allowedTools":["exec"],"disallowedTools":[]}})).await);
    let updated = client
        .rpc(
            "session.model.update",
            json!({"sessionId":sid,"branchId":"main","providerId":"local","modelId":"beta"}),
        )
        .await;
    assert_ok(&updated);
    assert_ok(&client.rpc("session.idle", main.clone()).await);
    let policy = client.rpc("session.permission.get", main.clone()).await;
    assert_eq!(policy["result"]["policy"]["preset"], "read-only");
    let inside: i64 = store
        .connection()
        .query_row(
            "SELECT sequence FROM timeline_events WHERE session_id=?1 AND branch_id='main' \
             AND json_extract(body, '$.record.batch_end') > sequence LIMIT 1",
            [&sid],
            |row| row.get(0),
        )
        .unwrap();
    let (code, message) = error(&fork(&mut client, &sid, inside as u64).await);
    assert_eq!(code, "session_invalid_input");
    assert!(message.contains("inside an atomic batch"), "{message}");

    let at = source.sequence("main").unwrap();
    let fid = forked(&fork(&mut client, &sid, at).await);
    let fork = agent.get_session(&fid).unwrap();
    let forked_main = json!({"sessionId":fid,"branchId":"main"});
    assert_eq!(
        client
            .rpc("session.permission.get", forked_main.clone())
            .await["result"],
        policy["result"]
    );
    turn(&mut client, &fid, "in the fork").await;
    let tail = history(&fork, "main").await.split_off(at as usize);
    assert!(!store.output(&fid).exists(), "the fork ran no command");
    assert_eq!(
        failed_creations(&tail),
        Vec::<String>::new(),
        "the fork records no creation failure: {:?}",
        keys(&tail)
    );
    let opening = tail
        .iter()
        .position(
            |event| matches!(&event.kind, EventKind::InputMessage(data) if data.user.is_some()),
        )
        .map_or(&tail[..], |own| &tail[..own]);
    assert!(
        !keys(opening).iter().any(|key| WORK.contains(key)),
        "the fork starts nothing: {:?}",
        keys(opening)
    );
    assert!(
        fork.state(&child).is_err(),
        "the child is not an open line of the fork"
    );
    assert_eq!(
        line_end(&line_events(&mut client, &fid, &child).await).source,
        dim_agent_types::BranchSource::Host {
            operation_id: "session.fork".into()
        },
        "the fork ends the copied line and copies none of its work"
    );
    assert!(
        !keys(&branch_events(&source, &child, ..).await.unwrap()).contains(&"exec/ended"),
        "the source's task still runs"
    );
    let calls: Vec<String> = history(&fork, "main")
        .await
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ModelCall(data) => Some(data.request.model_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(calls.last().map(String::as_str), Some("beta"), "{calls:?}");

    assert_ok(&client.rpc("session.delete", json!({"sessionId":sid})).await);
    assert!(
        store.output(&sid).exists(),
        "the fork's output rows keep the source directory"
    );
    assert!(store.rows(&sid).is_empty());
    assert!(!store.rows(&fid).is_empty());
    let forked_output: String = store
        .connection()
        .query_row(
            "SELECT path FROM session_output_owners WHERE session_id=?1 ORDER BY path LIMIT 1",
            [&fid],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        std::fs::read(&forked_output).is_ok(),
        "the fork can read {forked_output}"
    );

    let task_id = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some(data.task_id.clone()),
            _ => None,
        })
        .unwrap();
    let output = client
        .rpc(
            "session.exec.output.page",
            json!({"sessionId":fid,"branchId":"main","taskId":task_id,"cursor":0,"limit":4096}),
        )
        .await;
    assert_ok(&output);
    assert!(
        output["result"]["text"]
            .as_str()
            .unwrap()
            .contains("finished"),
        "{output}"
    );
    let stopped = client
        .rpc(
            "session.exec.stop",
            json!({"sessionId":fid,"branchId":"main","taskId":task_id}),
        )
        .await;
    assert_ok(&stopped);
    assert_ok(&client.rpc("session.delete", json!({"sessionId":fid})).await);
    assert!(
        !store.output(&sid).exists(),
        "the last owner's delete removes the directory"
    );
    assert!(store.rows(&fid).is_empty());
    drop((client, fork, source, agent));
    let socket = server.unix_path.clone().unwrap();
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(socket.parent().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_opening_reaches_v3_clients_after_the_copied_facts() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = forked(&client.rpc("session.create", create(json!(["wait"]))).await);
    turn(&mut client, &sid, "first").await;
    let source = agent.get_session(&sid).unwrap();
    let at = source.sequence("main").unwrap();
    assert!(at > 0, "the cut is past the opening");
    let fid = forked(&fork(&mut client, &sid, at).await);

    async fn read(client: &mut Client, session: &str) -> Value {
        let reply = client
            .rpc(
                "session.history",
                json!({"sessionId":session,"branchId":"main","after":0,"limit":256}),
            )
            .await;
        assert_ok(&reply);
        reply
    }
    fn opening(reply: &Value) -> Option<usize> {
        reply["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .position(|event| event["type"] == "session" && event["name"] == "forked")
    }

    let mut v3 = read(&mut client, &fid).await;
    for _ in 0..500 {
        if opening(&v3).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        v3 = read(&mut client, &fid).await;
    }
    let events = v3["result"]["events"].as_array().unwrap();
    let index = opening(&v3).unwrap_or_else(|| panic!("v3 reads the fork's opening: {v3}"));
    assert_eq!(events[index]["sequence"], json!(at + 1), "{v3}");
    assert!(
        events[..index]
            .iter()
            .all(|event| event["sequence"].as_u64().unwrap() <= at),
        "every copied fact precedes the opening: {v3}"
    );

    drop((client, source, agent));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_a_branch_awaiting_prompt_migration_answers_its_instruction() {
    use dim_agent_capabilities::prompt::Prompt;
    use dim_agent_runtime::{ConfigureOutcome, PromptSourceTarget};
    use dim_agent_types::{PromptDelivery, PromptEntry, PromptScope};

    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = forked(&client.rpc("session.create", create(json!(["wait"]))).await);
    turn(&mut client, &sid, "first").await;
    let prompt = agent
        .get_session(&sid)
        .unwrap()
        .line("main")
        .and_then(|owner| owner.service::<Prompt>())
        .unwrap();
    let scope = PromptScope::Branch {
        timeline: "main".into(),
    };
    let target = PromptSourceTarget {
        source: "domain-state".into(),
        scope: scope.clone(),
    };
    for version in ["first", "latest"] {
        let entry = PromptEntry {
            source: target.source.clone(),
            version: version.into(),
            body: format!("{version} domain state"),
            scope: scope.clone(),
            delivery: PromptDelivery::State,
            order: 0,
        };
        assert_eq!(
            prompt
                .configure(dim_agent_capabilities::prompt::PromptConfigure {
                    sources: vec![dim_agent_capabilities::prompt::PromptSourceAdoption {
                        target: target.clone(),
                        entry: Some(entry),
                        version: None,
                    }],
                    ..Default::default()
                })
                .await
                .unwrap(),
            ConfigureOutcome::Adopted
        );
    }
    let at = agent.get_session(&sid).unwrap().sequence("main").unwrap();
    drop((client, prompt, agent));
    server.shutdown();
    server.join().await.unwrap();
    let connection = store.connection();
    let removed = connection
        .execute(
            "DELETE FROM timeline_events WHERE session_id=?1 AND kind='prompt-state/recovered'",
            [&sid],
        )
        .unwrap();
    assert!(removed > 0, "the seed saved references to drop");
    drop(connection);

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let refused = fork(&mut client, &sid, at).await;
    assert_eq!(
        refused["error"]["code"],
        json!(-32000),
        "the refusal is the producer's, not the framework's: {refused}"
    );
    assert_eq!(
        refused["error"]["data"]["appError"],
        json!("session_invalid_input"),
        "a migration the user can run is invalid input, not an internal fault: {refused}"
    );
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("dimcode --migrate-prompt-references"),
        "the client reads the command that repairs the source: {refused}"
    );

    drop((client, agent));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fork_checks_its_expected_configuration_on_the_root() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = forked(
        &client
            .rpc("session.create", create(json!(["branch"])))
            .await,
    );
    let source = agent.get_session(&sid).unwrap();
    source.idle("main").await.unwrap();
    adopt(&source, "main", "alpha").await;

    let head = source.sequence("main").unwrap();
    let line = branch(&mut client, &sid, head, "worker work").await;
    source.idle(&line).await.unwrap();
    adopt(&source, &line, "beta").await;
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":sid,"branchId":line}),
            )
            .await,
    );

    let refused = fork_expecting(&mut client, &sid, head, json!({"modelId":"beta"})).await;
    let (code, message) = error(&refused);
    assert_eq!(code, "session_config_mismatch", "{message}");
    assert!(message.contains("modelId"), "{message}");
    let created = fork_expecting(&mut client, &sid, head, json!({"modelId":"alpha"})).await;
    assert!(!forked(&created).is_empty(), "{created}");

    drop((client, agent));
    server.shutdown();
    server.join().await.unwrap();
}

async fn adopt(session: &Session, branch: &str, model: &str) {
    session
        .line(branch)
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(dim_agent_types::ModelSelection {
                provider_id: "mock".into(),
                model_id: model.into(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
}

async fn fork_expecting(client: &mut Client, session: &str, at: u64, expected: Value) -> Value {
    let request = client
        .send(
            "session.fork",
            json!({"sessionId":session,"at":at,"expectedConfig":expected}),
        )
        .await;
    client.response_with_timeout(request, FLOW_GUARD).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mobile_fork_resolves_message_boundaries_without_creating_a_session() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let sid = session(&mut client).await;
    let request = |anchor: Value| json!({"sessionId":sid,"branchId":"main","anchor":anchor});
    let unattached = client
        .rpc(
            "session.fork.resolve",
            request(json!({"kind":"user","id":"missing"})),
        )
        .await;
    assert_eq!(error(&unattached).0, "invalid_params");
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.fork.resolve"))
    );
    turn(&mut client, &sid, "first phone message").await;
    turn(&mut client, &sid, "second phone message").await;
    turn(&mut client, &sid, "tool:wait {\"millis\":1}").await;
    let source = agent.get_session(&sid).unwrap();
    let events = history(&source, "main").await;
    let second = events.iter().find(|event| {
        matches!(&event.kind, EventKind::InputMessage(data) if data.user.as_ref().is_some_and(|user| user.content == vec![dim_agent_types::ContentBlock::Text { text: "second phone message".into() }]))
    }).unwrap();
    let first_answer = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::Text(data) if data.delta.contains("first phone message") => {
                Some((event.sequence, &data.request_id))
            }
            _ => None,
        })
        .unwrap();
    let tool_result = events
        .iter()
        .find(|event| matches!(&event.kind, EventKind::ToolResult(_)))
        .unwrap();
    let before = count(&store, "SELECT count(*) FROM session_catalog", []);
    let head = client
        .rpc(
            "session.fork.resolve",
            json!({"sessionId":sid,"branchId":"main"}),
        )
        .await;
    assert_ok(&head);
    assert_eq!(head["result"]["at"], source.sequence("main").unwrap());
    let user = client
        .rpc(
            "session.fork.resolve",
            request(json!({"kind":"user","id":second.id})),
        )
        .await;
    assert_ok(&user);
    assert_eq!(user["result"]["at"], second.sequence - 1);
    let assistant = client
        .rpc(
            "session.fork.resolve",
            request(json!({"kind":"assistant","id":first_answer.1})),
        )
        .await;
    assert_ok(&assistant);
    let cut = assistant["result"]["at"].as_u64().unwrap();
    assert!(cut >= first_answer.0 && cut < second.sequence);
    for (params, code) in [
        (
            request(json!({"kind":"result","id":tool_result.id})),
            "session_invalid_input",
        ),
        (
            request(json!({"kind":"assistant","id":"missing"})),
            "session_invalid_input",
        ),
        (
            json!({"sessionId":sid,"branchId":"child"}),
            "invalid_params",
        ),
    ] {
        let rejected = client.rpc("session.fork.resolve", params).await;
        assert_eq!(error(&rejected).0, code, "{rejected}");
    }
    assert_eq!(
        count(&store, "SELECT count(*) FROM session_catalog", []),
        before
    );
    let copy = forked(&fork(&mut client, &sid, cut).await);
    let found = client
        .rpc("session.catalog", json!({"sessionIds":[copy],"limit":1}))
        .await;
    assert_ok(&found);
    assert_eq!(found["result"]["sessions"][0]["sessionId"], copy);
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":copy}))
            .await,
    );
    let read = client
        .rpc(
            "session.history",
            json!({"sessionId":copy,"branchId":"main"}),
        )
        .await;
    assert_ok(&read);
    assert!(read.to_string().contains("first phone message"));
    assert!(!read.to_string().contains("second phone message"));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_fork_distinguishes_image_only_user_input_from_injected_blocks() {
    use dim_agent_types::{InputBlock, InputMessageData};

    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let sid = session(&mut client).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    turn(&mut client, &sid, "before both inputs").await;
    let source = agent.get_session(&sid).unwrap();
    let root = json!({"sessionId":sid,"branchId":"main"});
    let anchor =
        |id: &str| json!({"sessionId":sid,"branchId":"main","anchor":{"kind":"user","id":id}});
    let rest = client.rpc("session.fork.resolve", root.clone()).await;
    assert_ok(&rest);
    let injected = source
        .input(
            InputMessageData {
                blocks: vec![InputBlock::Raw {
                    text: "injected context".into(),
                    key: None,
                    retire: false,
                }],
                ..Default::default()
            },
            "main",
        )
        .await
        .unwrap();
    assert_eq!(rest["result"]["at"], injected.sequence - 1);
    let sessions = || count(&store, "SELECT count(*) FROM session_catalog", []);
    let before = sessions();
    let refused = client
        .rpc("session.fork.resolve", anchor(&injected.id))
        .await;
    assert_eq!(error(&refused).0, "session_invalid_input", "{refused}");
    assert_eq!(sessions(), before);

    source.idle("main").await.unwrap();
    let rest = client.rpc("session.fork.resolve", root).await;
    assert_ok(&rest);
    let image = source
        .input(
            serde_json::from_value(json!({
                "user": {"content": [{"type":"image", "source": {
                    "type":"url", "mediaType":"image/png", "url":"https://example.test/image.png"
                }}]}
            }))
            .unwrap(),
            "main",
        )
        .await
        .unwrap();
    assert_eq!(rest["result"]["at"], image.sequence - 1);
    source.idle("main").await.unwrap();
    let point = client.rpc("session.fork.resolve", anchor(&image.id)).await;
    assert_ok(&point);
    assert_eq!(point["result"]["at"], image.sequence - 1);
    let copy = forked(&fork(&mut client, &sid, point["result"]["at"].as_u64().unwrap()).await);
    let copied = agent.get_session(&copy).unwrap();
    copied.idle("main").await.unwrap();
    let events = history(&copied, "main").await;
    assert!(events.iter().any(|event| event.id == injected.id));
    assert!(!events.iter().any(|event| event.id == image.id));
    assert!(
        events
            .iter()
            .filter(|event| event.sequence >= image.sequence)
            .all(|event| !WORK.contains(&event.kind.key()))
    );
    assert_eq!(sessions(), before + 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_fork_rejects_withdrawn_and_replaced_message_ids_after_reconnect() {
    let store = Store::new();
    let (server, mut requests, release) = session_typescript::start(store.config()).await;
    let mut desktop = Client::new_version(&server, false, 4).await;
    let mut params = create(json!(["native_slow"]));
    params["permissionPolicy"]["allowedTools"] = json!(["native_slow"]);
    let sid = forked(&desktop.rpc("session.create", params).await);
    assert_ok(
        &desktop
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":"tool:native_slow {}"}),
            )
            .await,
    );
    requests.recv().await.unwrap();
    let mut phone =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let attach = json!({"sessionId":sid});
    assert_ok(&phone.rpc("session.attach", attach.clone()).await);
    let mut originals = vec![];
    for text in ["edit me", "withdraw me"] {
        let submission = uuid::Uuid::new_v4().to_string();
        let sent = phone
            .rpc(
                "session.submit",
                json!({
                    "sessionId": sid, "branchId": "main", "submissionId": submission,
                    "mode": "queue", "text": text
                }),
            )
            .await;
        assert_ok(&sent);
        originals.push((submission, sent["result"]["event"]["id"].clone()));
    }
    drop(phone);
    let deleted = desktop
        .rpc(
            "session.input.withdraw",
            json!({"sessionId":sid,"branchId":"main","inputId":originals[1].1}),
        )
        .await;
    assert_eq!(deleted["result"]["status"], "deleted", "{deleted}");
    let edited = desktop
        .rpc(
            "session.input.update",
            json!({
                "sessionId": sid, "branchId": "main", "inputId": originals[0].1,
                "user": {"content": [{"type": "text", "text": "replacement"}]}
            }),
        )
        .await;
    assert_eq!(edited["result"]["status"], "updated", "{edited}");
    assert_ne!(edited["result"]["inputId"], originals[0].1);
    release.notify_one();
    let source = server.agent().unwrap().get_session(&sid).unwrap();
    source.idle("main").await.unwrap();
    let mut phone =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    assert_ok(&phone.rpc("session.attach", attach).await);
    let anchor =
        |id: &Value| json!({"sessionId":sid,"branchId":"main","anchor":{"kind":"user","id":id}});
    let missing = phone
        .rpc("session.fork.resolve", anchor(&json!("missing")))
        .await;
    assert_eq!(error(&missing).0, "session_invalid_input");
    let page = phone
        .rpc(
            "session.history",
            json!({"sessionId": sid,"branchId": "main"}),
        )
        .await;
    assert_ok(&page);
    let rows = page["result"]["events"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["id"] == edited["result"]["inputId"])
    );
    let before = count(&store, "SELECT count(*) FROM session_catalog", []);
    for (submission, id) in originals {
        assert!(
            rows.iter()
                .any(|row| row["name"] == "deleted" && row["data"]["input_id"] == id)
        );
        let stale = phone.rpc("session.fork.resolve", anchor(&id)).await;
        assert_eq!(error(&stale), error(&missing), "{stale}");
        let receipt = phone
            .rpc(
                "session.input_lookup",
                json!({"sessionId":sid,"branchId":"main","submissionId":submission}),
            )
            .await;
        assert_eq!(receipt["result"]["event"]["id"], id, "{receipt}");
    }
    assert_eq!(
        count(&store, "SELECT count(*) FROM session_catalog", []),
        before
    );
    server.shutdown();
    server.join().await.unwrap();
}

pub(super) async fn turn_on(client: &mut Client, session: &str, branch: &str, text: &str) -> u64 {
    let reply = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"branchId":branch,"text":text}),
        )
        .await;
    assert_ok(&reply);
    let sequence = reply["result"]["event"]["sequence"].as_u64().unwrap();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session,"branchId":branch}),
            )
            .await,
    );
    sequence
}

pub(super) async fn replace_message(
    client: &mut Client,
    session: &str,
    parent: &str,
    at: u64,
    text: &str,
) -> (String, u64) {
    let reply = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": session,
                "parentBranchId": parent,
                "at": at,
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "text": text,
            }),
        )
        .await;
    assert_ok(&reply);
    (
        reply["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned(),
        reply["result"]["event"]["sequence"].as_u64().unwrap(),
    )
}

fn input_text(event: &AgentEvent) -> Option<&str> {
    let EventKind::InputMessage(data) = &event.kind else {
        return None;
    };
    data.user.as_ref().and_then(|user| {
        user.content.iter().find_map(|block| match block {
            dim_agent_types::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
    })
}

pub(super) fn last_request(events: &[Arc<AgentEvent>]) -> Arc<dim_agent_types::ModelRequest> {
    events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ContextPrepare(data) => Some(data.request.clone()),
            EventKind::ModelCall(data) => Some(data.request.clone()),
            _ => None,
        })
        .expect("the line made a request")
}

pub(super) fn conversation(
    request: &dim_agent_types::ModelRequest,
) -> Vec<dim_agent_types::Message> {
    request
        .messages
        .iter()
        .filter(|message| {
            !matches!(
                &message.content,
                dim_agent_types::MessageContent::Text(text) if text.starts_with("<dim-state")
            )
        })
        .map(|message| (**message).clone())
        .collect()
}

fn last_requested_text(events: &[Arc<AgentEvent>]) -> String {
    let request = last_request(events);
    request
        .messages
        .iter()
        .map(|message| match &message.content {
            dim_agent_types::MessageContent::Text(text) => text.clone(),
            dim_agent_types::MessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    dim_agent_types::MessagePart::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fork_keeps_a_root_request_but_refuses_a_child_after_switching_back_to_root() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = session(&mut client).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    turn_on(&mut client, &sid, "main", "inherited").await;
    let source = agent.get_session(&sid).unwrap();
    let edit = turn_on(&mut client, &sid, "main", "original").await;
    let root = client
        .rpc("session.branches", json!({"sessionId":sid}))
        .await;
    assert_eq!(root["result"]["defaultBranchId"], "main");
    let head = source.sequence("main").unwrap();

    let (child, _) = replace_message(&mut client, &sid, "main", edit, "edited").await;
    source.idle(&child).await.unwrap();
    let current = client
        .rpc("session.branches", json!({"sessionId":sid}))
        .await;
    assert_eq!(current["result"]["defaultBranchId"], child);
    let copy = forked(&fork(&mut client, &sid, head).await);
    let events = history(&agent.get_session(&copy).unwrap(), "main").await;
    assert_eq!(input_texts(&events), ["inherited", "original"]);

    let at = source.sequence(&child).unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":sid,"branchId":"main"}),
            )
            .await,
    );
    let refused = client
        .rpc(
            "session.fork",
            json!({"sessionId":sid,"branchId":child,"at":at}),
        )
        .await;
    assert_eq!(error(&refused).0, "invalid_params", "{refused}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_the_default_branch_copies_the_history_it_sees_and_no_children() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.fork.branch"))
    );
    let sid = session(&mut client).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    let first = turn_on(&mut client, &sid, "main", "first question").await;
    let source = agent.get_session(&sid).unwrap();
    let edited = replace_message(&mut client, &sid, "main", first, "edited question")
        .await
        .0;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":edited}))
            .await,
    );
    turn_on(&mut client, &sid, &edited, "second question").await;

    let resolved = client
        .rpc(
            "session.fork.resolve",
            json!({"sessionId":sid,"branchId":edited}),
        )
        .await;
    assert_ok(&resolved);
    let at = resolved["result"]["at"].as_u64().unwrap();
    assert_eq!(at, source.sequence(&edited).unwrap());
    let second = chain_events(&source, &edited, ..)
        .await
        .unwrap()
        .into_iter()
        .find(|event| input_text(event) == Some("second question"))
        .map(|event| (event.id.clone(), event.sequence))
        .unwrap();
    let anchored = client
        .rpc(
            "session.fork.resolve",
            json!({
                "sessionId": sid, "branchId": edited,
                "anchor": {"kind": "user", "id": second.0}
            }),
        )
        .await;
    assert_ok(&anchored);
    assert_eq!(anchored["result"]["at"].as_u64().unwrap(), second.1 - 1);

    let reply = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":edited,"at":at}),
        )
        .await;
    let reply = client.response_with_timeout(reply, FLOW_GUARD).await;
    let fid = forked(&reply);
    let fork = agent.get_session(&fid).unwrap();
    assert!(
        !fork.state("main").unwrap().running,
        "a fork starts nothing"
    );
    assert_eq!(
        fork.sequence("main").unwrap(),
        reply["result"]["sequence"].as_u64().unwrap()
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 AND branch_id<>'main'",
            [&fid]
        ),
        0,
        "a branch fork copies no child entries"
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM timeline_branches WHERE session_id=?1",
            [&fid]
        ),
        1
    );

    let events = chain_events(&fork, "main", ..).await.unwrap();
    let inputs: Vec<&str> = events
        .iter()
        .filter_map(|event| input_text(event))
        .collect();
    assert_eq!(inputs, vec!["edited question", "second question"]);
    let marker = events
        .iter()
        .position(|event| matches!(&event.kind, EventKind::SessionForked(_)))
        .expect("the fork record");
    assert!(
        !events[marker + 1..]
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TurnStart(_))),
        "a fork starts no turn"
    );
    let start = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::BranchStart(data) => Some(data),
            _ => None,
        })
        .expect("the forked chain keeps the opening batch of the branch it copies");
    assert!(start.parent.is_none(), "the copied opening has no parent");
    assert!(start.create_event.is_none());
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        EventKind::BranchCreate(_) | EventKind::BranchCreateFailed(_) | EventKind::BranchDefault(_)
    )));

    turn_on(&mut client, &fid, "main", "after the fork").await;
    let settled = chain_events(&fork, "main", ..).await.unwrap();
    let sent = last_requested_text(&settled);
    assert!(sent.contains("edited question"), "{sent}");
    assert!(sent.contains("second question"), "{sent}");
    assert!(sent.contains("after the fork"), "{sent}");
    assert!(!sent.contains("first question"), "{sent}");

    let again = client
        .send(
            "session.fork",
            json!({"sessionId":fid,"at":fork.sequence("main").unwrap()}),
        )
        .await;
    let again = client.response_with_timeout(again, FLOW_GUARD).await;
    let second_fork = forked(&again);
    assert_ne!(second_fork, fid);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fork_ignores_an_explicit_root_branch_and_refuses_other_lines() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":["wait","branch"],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    turn(&mut client, &sid, "first").await;
    let source = agent.get_session(&sid).unwrap();
    let other = branch(&mut client, &sid, source.sequence("main").unwrap(), "hello").await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":other}))
            .await,
    );
    let head = source.sequence("main").unwrap();
    let root = client
        .rpc(
            "session.fork.resolve",
            json!({"sessionId":sid,"branchId":"main"}),
        )
        .await;
    assert_ok(&root);
    assert_eq!(root["result"]["at"].as_u64().unwrap(), head);
    for params in [
        json!({"sessionId":sid,"branchId":other}),
        json!({"sessionId":sid,"branchId":""}),
    ] {
        let refused = client.rpc("session.fork.resolve", params).await;
        assert_eq!(error(&refused).0, "invalid_params", "{refused}");
    }
    for params in [
        json!({"sessionId":sid,"branchId":other,"at":source.sequence(&other).unwrap()}),
        json!({"sessionId":sid,"branchId":other,"at":head}),
    ] {
        let refused = client.send("session.fork", params).await;
        let refused = client.response_with_timeout(refused, FLOW_GUARD).await;
        assert_eq!(error(&refused).0, "invalid_params", "{refused}");
    }
    let refused = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":"","at":head}),
        )
        .await;
    let refused = client.response_with_timeout(refused, FLOW_GUARD).await;
    assert_eq!(error(&refused).0, "invalid_params", "{refused}");

    let plain = fork(&mut client, &sid, head).await;
    let explicit = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":"main","at":head}),
        )
        .await;
    let explicit = client.response_with_timeout(explicit, FLOW_GUARD).await;
    let plain_id = forked(&plain);
    let explicit_id = forked(&explicit);
    assert_ne!(plain_id, explicit_id);
    let a = chain_events(&agent.get_session(&plain_id).unwrap(), "main", ..)
        .await
        .unwrap();
    let b = chain_events(&agent.get_session(&explicit_id).unwrap(), "main", ..)
        .await
        .unwrap();
    assert_eq!(
        copied_keys(&a),
        copied_keys(&b),
        "an explicit root branch copies as the implicit one does"
    );
    server.shutdown();
    server.join().await.unwrap();
}

fn input_texts(events: &[Arc<AgentEvent>]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| input_text(event))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_after_editing_the_same_message_twice_keeps_the_conversation_before_it() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let sid = session(&mut client).await;
    turn_on(&mut client, &sid, "main", "first question").await;
    let second = turn_on(&mut client, &sid, "main", "second question").await;
    let source = agent.get_session(&sid).unwrap();
    let (first_edit, first_message) =
        replace_message(&mut client, &sid, "main", second, "edited second").await;
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":sid,"branchId":first_edit}),
            )
            .await,
    );
    let (second_edit, _) = replace_message(
        &mut client,
        &sid,
        &first_edit,
        first_message,
        "edited second, again",
    )
    .await;
    assert_ne!(second_edit, first_edit);
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":sid,"branchId":second_edit}),
            )
            .await,
    );

    let head = source.sequence(&second_edit).unwrap();
    let reply = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":second_edit,"at":head}),
        )
        .await;
    let reply = client.response_with_timeout(reply, FLOW_GUARD).await;
    let fid = forked(&reply);
    let fork = agent.get_session(&fid).unwrap();
    let events = chain_events(&fork, "main", ..).await.unwrap();
    assert_eq!(
        input_texts(&events),
        vec!["first question", "edited second, again"],
        "the conversation before the edited message survives the empty cut"
    );
    assert!(
        !events.iter().any(|event| {
            input_text(event)
                .is_some_and(|text| text == "second question" || text == "edited second")
        }),
        "replaced messages stay out of the fork"
    );
    let marker = events
        .iter()
        .position(|event| matches!(&event.kind, EventKind::SessionForked(_)))
        .expect("the fork record");
    assert!(
        !events[marker + 1..]
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TurnStart(_))),
        "a fork starts no turn"
    );
    turn_on(&mut client, &fid, "main", "after the fork").await;
    let settled = chain_events(&fork, "main", ..).await.unwrap();
    let sent = last_requested_text(&settled);
    assert!(sent.contains("first question"), "{sent}");
    assert!(sent.contains("edited second, again"), "{sent}");
    assert!(!sent.contains("second question"), "{sent}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_a_branch_edited_again_flattens_three_segments() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let sid = session(&mut client).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    turn_on(&mut client, &sid, "main", "first question").await;
    let second = turn_on(&mut client, &sid, "main", "second question").await;
    let source = agent.get_session(&sid).unwrap();
    let (edited, _) = replace_message(&mut client, &sid, "main", second, "edited second").await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":edited}))
            .await,
    );
    let third = turn_on(&mut client, &sid, &edited, "third question").await;
    let outside = source.sequence(&edited).unwrap();
    let (nested, _) = replace_message(&mut client, &sid, &edited, third, "edited third").await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":nested}))
            .await,
    );

    let refused = client
        .rpc(
            "session.fork",
            json!({"sessionId":sid,"branchId":edited,"at":outside}),
        )
        .await;
    assert_eq!(error(&refused).0, "invalid_params", "{refused}");
    let resolved = client
        .rpc(
            "session.fork.resolve",
            json!({"sessionId":sid,"branchId":edited}),
        )
        .await;
    assert_eq!(error(&resolved).0, "invalid_params", "{resolved}");

    let head = source.sequence(&nested).unwrap();
    let reply = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":nested,"at":head}),
        )
        .await;
    let reply = client.response_with_timeout(reply, FLOW_GUARD).await;
    let fid = forked(&reply);
    let fork = agent.get_session(&fid).unwrap();
    let events = chain_events(&fork, "main", ..).await.unwrap();
    assert_eq!(
        input_texts(&events),
        vec!["first question", "edited second", "edited third"]
    );
    let starts: Vec<&dim_agent_types::BranchStartData> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::BranchStart(data) => Some(data),
            _ => None,
        })
        .collect();
    assert_eq!(
        starts.len(),
        3,
        "each copied segment keeps its opening batch"
    );
    assert!(
        starts
            .iter()
            .all(|start| start.parent.is_none() && start.create_event.is_none()),
        "no copied opening names the line it was cut from"
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM timeline_branches WHERE session_id=?1",
            [&fid]
        ),
        1
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_survives_a_restart_and_can_be_edited_and_forked_again() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let sid = session(&mut client).await;
    turn_on(&mut client, &sid, "main", "first question").await;
    let second = turn_on(&mut client, &sid, "main", "second question").await;
    let source = agent.get_session(&sid).unwrap();
    let (edited, _) = replace_message(&mut client, &sid, "main", second, "edited second").await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":edited}))
            .await,
    );
    let head = source.sequence(&edited).unwrap();
    let reply = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":edited,"at":head}),
        )
        .await;
    let reply = client.response_with_timeout(reply, FLOW_GUARD).await;
    let fid = forked(&reply);
    drop(client);
    drop(source);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": fid}))
            .await,
    );
    let fork = agent.get_session(&fid).unwrap();
    let first = turn_on(&mut client, &fid, "main", "after the restart").await;
    let sent = last_requested_text(&chain_events(&fork, "main", ..).await.unwrap());
    assert!(sent.contains("first question"), "{sent}");
    assert!(sent.contains("edited second"), "{sent}");
    assert!(sent.contains("after the restart"), "{sent}");
    let (edited_again, _) =
        replace_message(&mut client, &fid, "main", first, "edited after the restart").await;
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":fid,"branchId":edited_again}),
            )
            .await,
    );
    let head = fork.sequence(&edited_again).unwrap();
    let reply = client
        .send(
            "session.fork",
            json!({"sessionId":fid,"branchId":edited_again,"at":head}),
        )
        .await;
    let reply = client.response_with_timeout(reply, FLOW_GUARD).await;
    let nested = forked(&reply);
    let nested_events = chain_events(&agent.get_session(&nested).unwrap(), "main", ..)
        .await
        .unwrap();
    assert_eq!(
        input_texts(&nested_events),
        vec![
            "first question",
            "edited second",
            "edited after the restart"
        ]
    );
    server.shutdown();
    server.join().await.unwrap();
}

const COMPACTION_SUMMARY: &str = "EARLIER-CONTEXT-SUMMARY";

struct ContextWindow;

impl ResolveContextModel for ContextWindow {
    fn resolve(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        _: CancellationToken,
    ) -> HostFuture<'_, Arc<dyn ContextModel>> {
        Box::pin(async move { Ok(window_facts(16_000, 200., &request)) })
    }
}

fn summary_diagnostics() -> StrategyDiagnostics {
    StrategyDiagnostics {
        model_call_count: 0,
        model_usage: None,
        record: CompactionStrategyRecord {
            kind: "summary".into(),
            details: JsonObject::new(),
        },
    }
}

struct SummarizeFirstTurn;

impl CompactionStrategy for SummarizeFirstTurn {
    fn name(&self) -> &str {
        "summary"
    }
    fn replacement_size(&self, _: &dyn ContextModel, _: f64) -> f64 {
        0.
    }
    fn compact(
        &self,
        input: CompactionInput,
        _: CancellationToken,
    ) -> HostFuture<'_, StrategyOutcome> {
        Box::pin(async move {
            let kept_user = input
                .history
                .iter()
                .filter(|entry| entry.operator)
                .nth(1)
                .map(|entry| entry.event_id.clone());
            let cut = kept_user
                .and_then(|event| {
                    input
                        .cuts
                        .iter()
                        .find(|cut| cut.retain_from == event && cut.within_limit)
                        .cloned()
                })
                .or_else(|| input.cut().cloned());
            let Some(cut) = cut else {
                return Ok(StrategyOutcome::Skipped {
                    reason: "the fixture found nothing to compact".into(),
                    diagnostics: summary_diagnostics(),
                });
            };
            Ok(StrategyOutcome::Completed {
                retain_from: cut.retain_from,
                replacement: vec![summary_message(COMPACTION_SUMMARY)],
                diagnostics: summary_diagnostics(),
            })
        })
    }
}

struct NoPrompt;

impl LoadPrompt for NoPrompt {
    fn load(
        &self,
        _: PromptSourceTarget,
        _: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async { Ok(None) })
    }
}

fn adopted_model() -> ConfigureUpdate {
    ConfigureUpdate {
        sources: vec![],
        model: Some(ModelSelection {
            provider_id: "mock".into(),
            model_id: "deterministic".into(),
            capability_snapshot: None,
            config: None,
            metadata: None,
        }),
    }
}

async fn launch_summarizing(store: &Store) -> (RunningServer, dim_agent_runtime::Agent) {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install_with_prompt(&mut builder, Arc::new(NoPrompt), Some(adopted_model()));
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .process_value(Arc::new(ModelHost(Arc::new(EchoModel))))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(Some(Arc::new(ContextWindow)))))
        .session_value(Arc::new(CompactionStrategyHost(Some(Arc::new(
            SummarizeFirstTurn,
        )))))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        )
        .require_feature(
            Feature::new("ContextMethods").session("ContextMethods", |names| {
                Ok(Box::new(ContextMethodsPlugin::new(names)?))
            }),
        );
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    builder.require_feature(
        Feature::new("ExpiryCutGate").branch("ExpiryCutGate", |names| {
            Ok(Box::new(ExpiryCutGate(names.key()?, names.key()?)))
        }),
    );
    let socket_dir = private_temp_dir("dim-fork-compaction-");
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.path().join("server.sock")),
            ..store.config()
        },
    )
    .await
    .unwrap();
    tokio::spawn(async move {
        let _socket_dir = socket_dir;
        std::future::pending::<()>().await;
    });
    let agent = server.agent().unwrap();
    (server, agent)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_the_default_branch_keeps_a_compaction_before_the_cut() {
    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let first = format!("first-turn-marker {}", "x".repeat(4000));
    turn_on(&mut client, &sid, "main", &first).await;
    turn_on(&mut client, &sid, "main", "second-turn-marker").await;
    let source = agent.get_session(&sid).unwrap();
    let compact = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":sid,"branchId":"main"}),
        )
        .await;
    assert_ok(&compact);
    assert_eq!(compact["result"]["status"], "completed", "{compact}");
    let third = turn_on(&mut client, &sid, "main", "third-turn-marker").await;
    let (edited, _) = replace_message(&mut client, &sid, "main", third, "replacement-marker").await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":edited}))
            .await,
    );
    turn_on(&mut client, &sid, &edited, "after-the-edit-marker").await;

    let at = source.sequence(&edited).unwrap();
    let reply = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":edited,"at":at}),
        )
        .await;
    let reply = client.response_with_timeout(reply, FLOW_GUARD).await;
    assert_ok(&reply);
    let fid = forked(&reply);
    let fork = agent.get_session(&fid).unwrap();
    turn_on(&mut client, &fid, "main", "in-the-fork-marker").await;

    let sent = last_requested_text(&chain_events(&fork, "main", ..).await.unwrap());
    assert!(sent.contains(COMPACTION_SUMMARY), "{sent}");
    assert!(sent.contains("second-turn-marker"), "{sent}");
    assert!(sent.contains("replacement-marker"), "{sent}");
    assert!(sent.contains("after-the-edit-marker"), "{sent}");
    assert!(sent.contains("in-the-fork-marker"), "{sent}");
    assert!(!sent.contains("first-turn-marker"), "{sent}");
    assert!(!sent.contains("third-turn-marker"), "{sent}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_the_default_branch_keeps_a_compaction_after_the_cut() {
    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let first = format!("first-turn-marker {}", "x".repeat(4000));
    turn_on(&mut client, &sid, "main", &first).await;
    let second = turn_on(&mut client, &sid, "main", "second-turn-marker").await;
    let source = agent.get_session(&sid).unwrap();
    let (edited, _) =
        replace_message(&mut client, &sid, "main", second, "replacement-marker").await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":edited}))
            .await,
    );
    turn_on(&mut client, &sid, &edited, "third-turn-marker").await;
    let compact = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":sid,"branchId":edited}),
        )
        .await;
    assert_ok(&compact);
    assert_eq!(compact["result"]["status"], "completed", "{compact}");

    let at = source.sequence(&edited).unwrap();
    let reply = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":edited,"at":at}),
        )
        .await;
    let reply = client.response_with_timeout(reply, FLOW_GUARD).await;
    assert_ok(&reply);
    let fid = forked(&reply);
    let fork = agent.get_session(&fid).unwrap();
    turn_on(&mut client, &fid, "main", "in-the-fork-marker").await;

    let sent = last_requested_text(&chain_events(&fork, "main", ..).await.unwrap());
    assert!(sent.contains(COMPACTION_SUMMARY), "{sent}");
    assert!(sent.contains("replacement-marker"), "{sent}");
    assert!(sent.contains("third-turn-marker"), "{sent}");
    assert!(sent.contains("in-the-fork-marker"), "{sent}");
    assert!(!sent.contains("first-turn-marker"), "{sent}");
    assert!(!sent.contains("second-turn-marker"), "{sent}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_the_default_branch_shares_files_and_output_past_the_source() {
    let store = Store::new();
    let work = store.0.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let (server, agent) = launch_configured(&store, &work).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":work,"tools":["exec","branch"],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    let sid = forked(&created);
    let source = agent.get_session(&sid).unwrap();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":"tool:exec {\"command\":\"sleep 1; printf command-output-marker\",\"runInBackground\":true,\"timeoutMs\":-1}"}),
            )
            .await,
    );
    let task = settled("the command starts", async {
        loop {
            let events = chain_events(&source, "main", ..).await.unwrap();
            if let Some(task) = events.iter().find_map(|event| match &event.kind {
                EventKind::ExecStarted(data) => Some(data.task_id.clone()),
                _ => None,
            }) {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    settled("the command finishes and wakes its line", async {
        loop {
            let events = chain_events(&source, "main", ..).await.unwrap();
            let ended = events.iter().find_map(|event| match &event.kind {
                EventKind::ExecEnded(data) if data.task_id == task => Some(event.sequence),
                _ => None,
            });
            let woken = ended.is_some_and(|ended| {
                events
                    .iter()
                    .any(|event| event.sequence > ended && event.kind.key() == "turn/end")
            });
            if woken {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    let second = turn_on(&mut client, &sid, "main", "second-question-marker").await;
    let file = store.own_file(&sid);
    let events = chain_events(&source, "main", ..).await.unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(&event.kind, EventKind::ExecEnded(data) if data.task_id == task))
    );

    let (edited, _) =
        replace_message(&mut client, &sid, "main", second, "edited-second-marker").await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":edited}))
            .await,
    );
    let at = source.sequence(&edited).unwrap();
    let reply = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":edited,"at":at}),
        )
        .await;
    let reply = client.response_with_timeout(reply, FLOW_GUARD).await;
    assert_ok(&reply);
    let fid = forked(&reply);
    assert_ok(&client.rpc("session.delete", json!({"sessionId":sid})).await);

    let output = client
        .rpc(
            "session.exec.output.page",
            json!({"sessionId":fid,"branchId":"main","taskId":task,"cursor":0,"limit":4096}),
        )
        .await;
    assert_ok(&output);
    assert!(
        output["result"]["text"]
            .as_str()
            .unwrap()
            .contains("command-output-marker"),
        "{output}"
    );
    assert_eq!(
        std::fs::read(store.file(&file).join("paste.txt")).unwrap(),
        b"pasted"
    );
    let owners: Vec<String> = store
        .connection()
        .prepare("SELECT session_id FROM session_file_owners WHERE file_id=?1")
        .unwrap()
        .query_map([&file], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(owners, [fid]);
    assert!(
        store.output(&sid).exists(),
        "the fork keeps the output directory"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_of_the_default_branch_drops_the_ancestors_queued_input_and_command() {
    let store = Store::new();
    let work = store.0.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let (server, agent) = launch_configured(&store, &work).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":work,"tools":["exec","branch"],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    let sid = forked(&created);
    let source = agent.get_session(&sid).unwrap();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":"tool:exec {\"command\":\"sleep 60\",\"runInBackground\":true,\"timeoutMs\":-1}"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    let task = branch_events(&source, "main", ..)
        .await
        .unwrap()
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ExecStarted(data) => Some(data.task_id.clone()),
            _ => None,
        })
        .expect("the command started");
    let running = branch_events(&source, "main", ..)
        .await
        .unwrap()
        .iter()
        .any(|event| matches!(&event.kind, EventKind::ExecEnded(data) if data.task_id == task));
    assert!(!running, "the command is still running");

    let queued = client
        .rpc(
            "session.submit",
            json!({"sessionId":sid,"branchId":"main","text":"queued before the child","mode":"queue"}),
        )
        .await;
    assert_ok(&queued);
    let queued_id = queued["result"]["event"]["id"].as_str().unwrap().to_owned();
    let cut = queued["result"]["event"]["sequence"].as_u64().unwrap();
    let events = branch_events(&source, "main", ..).await.unwrap();
    let settled_input: Vec<u64> = events
        .iter()
        .filter(|event| event.sequence <= cut)
        .filter(|event| match &event.kind {
            EventKind::InputApplied(data) => data.input_id == queued_id,
            EventKind::InputConsumed(data) => data.input_id == queued_id,
            EventKind::InputDeleted(data) => data.input_id == queued_id,
            _ => false,
        })
        .map(|event| event.sequence)
        .collect();
    assert!(
        settled_input.is_empty(),
        "the queued input {queued_id} is still unconsumed through {cut}: {settled_input:?}"
    );

    let child = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":sid,"parentBranchId":"main","at":cut,"prompt":"child question"}),
        )
        .await;
    assert_ok(&child);
    let child = child["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":child}))
            .await,
    );
    let child_input = branch_events(&source, &child, ..)
        .await
        .unwrap()
        .iter()
        .find(|event| matches!(&event.kind, EventKind::InputMessage(data) if data.user.is_some()))
        .map(|event| event.sequence)
        .unwrap();
    let (edited, _) = replace_message(
        &mut client,
        &sid,
        &child,
        child_input,
        "edited child question",
    )
    .await;
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":edited}))
            .await,
    );

    let at = source.sequence(&edited).unwrap();
    let reply = client
        .send(
            "session.fork",
            json!({"sessionId":sid,"branchId":edited,"at":at}),
        )
        .await;
    let reply = client.response_with_timeout(reply, FLOW_GUARD).await;
    assert_ok(&reply);
    let fid = forked(&reply);
    let fork = agent.get_session(&fid).unwrap();
    let before = chain_events(&fork, "main", ..).await.unwrap();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":fid,"branchId":"main"}))
            .await,
    );
    let resting = chain_events(&fork, "main", ..).await.unwrap();
    assert_eq!(
        resting.len(),
        before.len(),
        "the fork starts no work of its own"
    );
    assert!(!fork.state("main").unwrap().running);
    assert!(
        !resting
            .iter()
            .any(|event| input_text(event) == Some("queued before the child"))
    );
    assert!(!resting.iter().any(|event| {
        matches!(&event.kind, EventKind::ExecStarted(data) if data.task_id == task)
    }));

    turn_on(&mut client, &fid, "main", "after-the-fork-marker").await;
    let settled_events = chain_events(&fork, "main", ..).await.unwrap();
    let sent = last_requested_text(&settled_events);
    assert!(sent.contains("edited child question"), "{sent}");
    assert!(sent.contains("after-the-fork-marker"), "{sent}");
    assert!(!sent.contains("queued before the child"), "{sent}");
    let marker = settled_events
        .iter()
        .position(|event| matches!(&event.kind, EventKind::SessionForked(_)))
        .expect("the fork record");
    assert_eq!(
        settled_events[marker..]
            .iter()
            .filter(|event| matches!(&event.kind, EventKind::TurnStart(_)))
            .count(),
        1,
        "only the turn the user sent runs"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_refuses_a_default_tool_line() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let sid = forked(
        &client
            .rpc(
                "session.create",
                json!({
                    "cwd": std::env::temp_dir(),
                    "tools": ["branch", "wait"],
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await,
    );
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    let source = agent.get_session(&sid).unwrap();
    turn_on(
        &mut client,
        &sid,
        "main",
        "tool:branch {\"action\":\"create\",\"prompt\":\"child work\"}",
    )
    .await;
    let directory = client
        .rpc("session.branches", json!({"sessionId":sid}))
        .await;
    assert_ok(&directory);
    let child = directory["result"]["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["parentBranchId"] == "main")
        .unwrap()["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    source.idle(&child).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":sid,"branchId":child}),
            )
            .await,
    );
    source.idle(&child).await.unwrap();
    let resolved = client
        .rpc(
            "session.fork.resolve",
            json!({"sessionId":sid,"branchId":child}),
        )
        .await;
    let request = client
        .send(
            "session.fork",
            json!({
                "sessionId":sid,"branchId":child,"at":source.sequence(&child).unwrap()
            }),
        )
        .await;
    let result = client.response_with_timeout(request, FLOW_GUARD).await;
    let old = turn_on(&mut client, &sid, &child, "operator question on tool line").await;
    let (edited, _) = replace_message(&mut client, &sid, &child, old, "edited by operator").await;
    source.idle(&edited).await.unwrap();
    let allowed = client
        .rpc(
            "session.fork.resolve",
            json!({"sessionId":sid,"branchId":edited}),
        )
        .await;
    assert_ok(&allowed);
    let at = allowed["result"]["at"].as_u64().unwrap();
    let fid = review2_fork_line(&mut client, &sid, &edited, at).await;
    let copy = agent.get_session(&fid).unwrap();
    let messages = history(&copy, "main").await;
    assert!(
        messages
            .iter()
            .any(|e| input_text(e) == Some("edited by operator"))
    );
    assert!(
        !messages
            .iter()
            .any(|e| input_text(e) == Some("operator question on tool line"))
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        resolved["error"]["code"], -32602,
        "resolve={resolved}, fork={result}"
    );
    assert_eq!(result["error"]["code"], -32602, "{result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_does_not_revive_an_unconsumed_runtime_append() {
    use dim_agent_types::{InputBlock, InputMessageData, InputMode};
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    turn_on(&mut client, &sid, "main", "kept").await;
    let line = source.line("main").unwrap();
    let note = line
        .timeline()
        .append(
            EventKind::InputMessage(InputMessageData {
                mode: Some(InputMode::Append),
                blocks: vec![InputBlock::Raw {
                    text: "runtime-parent-only-marker".into(),
                    key: None,
                    retire: false,
                }],
                ..Default::default()
            })
            .into(),
        )
        .unwrap();
    line.timeline().published(note.sequence).await.unwrap();
    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId":sid,"branchId":"main","mode":"append","text":"inherited-operator-marker"
            }),
        )
        .await;
    assert_ok(&submitted);
    let old = turn_on(&mut client, &sid, "main", "old question").await;
    let (child, _) = replace_message(&mut client, &sid, "main", old, "edited question").await;
    source.idle(&child).await.unwrap();
    let request = client
        .send(
            "session.fork",
            json!({
                "sessionId":sid,"branchId":child,"at":source.sequence(&child).unwrap()
            }),
        )
        .await;
    let fid = forked(&client.response_with_timeout(request, FLOW_GUARD).await);
    let copy = agent.get_session(&fid).unwrap();
    turn_on(&mut client, &sid, &child, "continue").await;
    turn_on(&mut client, &fid, "main", "continue").await;
    let child_events = history(&source, &child).await;
    let copy_events = history(&copy, "main").await;
    let on_child = last_requested_text(&child_events);
    let on_copy = last_requested_text(&copy_events);
    let child_request = last_request(&child_events);
    let copy_request = last_request(&copy_events);
    assert_eq!(
        conversation(&child_request),
        conversation(&copy_request),
        "the copied continuation sends the same conversation"
    );
    assert_eq!(
        child_request.system, copy_request.system,
        "the copied continuation sends the same system prompt"
    );
    assert_eq!(
        child_request.tools, copy_request.tools,
        "the copied continuation offers the same tools"
    );
    server.shutdown();
    server.join().await.unwrap();
    for sent in [&on_child, &on_copy] {
        assert!(sent.contains("continue"), "{sent}");
        assert_eq!(
            sent.matches("inherited-operator-marker").count(),
            1,
            "{sent}"
        );
        assert!(!sent.contains("runtime-parent-only-marker"), "{sent}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_can_fork_again_before_the_copied_message() {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure, PromptSourceAdoption};
    use dim_agent_types::{PromptDelivery, PromptScope};
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    turn_on(&mut client, &sid, "main", "original prefix").await;
    let prompt = source
        .line("main")
        .and_then(|line| line.service::<Prompt>())
        .unwrap();
    let target = PromptSourceTarget {
        source: "domain-state".into(),
        scope: PromptScope::Branch {
            timeline: "main".into(),
        },
    };
    for version in ["first", "latest"] {
        let entry = PromptEntry {
            source: target.source.clone(),
            version: version.into(),
            body: format!("{version} domain state"),
            scope: target.scope.clone(),
            delivery: PromptDelivery::State,
            order: 0,
        };
        prompt
            .configure(PromptConfigure {
                sources: vec![PromptSourceAdoption {
                    target: target.clone(),
                    entry: Some(entry),
                    version: None,
                }],
                ..Default::default()
            })
            .await
            .unwrap();
    }
    turn_on(&mut client, &sid, "main", "kept after changes").await;
    let old = turn_on(&mut client, &sid, "main", "old question").await;
    let (child, _) = replace_message(&mut client, &sid, "main", old, "edited question").await;
    source.idle(&child).await.unwrap();
    let request = client
        .send(
            "session.fork",
            json!({
                "sessionId":sid,"branchId":child,"at":source.sequence(&child).unwrap()
            }),
        )
        .await;
    let fid = forked(&client.response_with_timeout(request, FLOW_GUARD).await);
    let copy = agent.get_session(&fid).unwrap();
    let events = history(&copy, "main").await;
    let cut = events
        .iter()
        .find(|event| input_text(event) == Some("edited question"))
        .unwrap()
        .sequence
        - 1;
    assert!(
        events
            .iter()
            .filter(|event| event.sequence <= cut && event.kind.key() == "prompt/changed")
            .count()
            >= 2
    );
    let reply = fork(&mut client, &fid, cut).await;
    server.shutdown();
    server.join().await.unwrap();
    assert_ok(&reply);
}

fn review2_prompt(
    name: &str,
    body: &str,
    delivery: dim_agent_types::PromptDelivery,
) -> dim_agent_capabilities::prompt::PromptConfigure {
    use dim_agent_capabilities::prompt::{PromptConfigure, PromptSourceAdoption};
    use dim_agent_types::PromptScope;

    let target = PromptSourceTarget {
        source: name.into(),
        scope: PromptScope::Branch {
            timeline: "main".into(),
        },
    };
    let entry = PromptEntry {
        source: target.source.clone(),
        version: body.into(),
        body: body.into(),
        scope: target.scope.clone(),
        delivery,
        order: 0,
    };
    PromptConfigure {
        sources: vec![PromptSourceAdoption {
            target,
            entry: Some(entry),
            version: None,
        }],
        ..Default::default()
    }
}

async fn review2_fork_line(client: &mut Client, sid: &str, branch: &str, at: u64) -> String {
    forked(
        &client
            .rpc(
                "session.fork",
                json!({"sessionId":sid, "branchId":branch, "at":at}),
            )
            .await,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review2_redelivering_a_pending_parent_rule_matches_the_edited_line() {
    use dim_agent_capabilities::prompt::{Prompt, snapshot};
    use dim_agent_types::PromptDelivery;

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    let parent = source.line("main").unwrap().service::<Prompt>().unwrap();
    parent
        .configure(review2_prompt(
            "review2-system",
            "baseline",
            PromptDelivery::System,
        ))
        .await
        .unwrap();
    turn_on(&mut client, &sid, "main", "kept prefix").await;
    let marker = "review2-must-reach-the-model";
    let change = review2_prompt("review2-rule", marker, PromptDelivery::Context);
    let target = change.sources[0].target.clone();
    let key = (target.source.clone(), target.scope.clone());
    parent.configure(change.clone()).await.unwrap();
    let old = turn_on(&mut client, &sid, "main", "discarded turn").await;
    assert!(last_requested_text(&history(&source, "main").await).contains(marker));
    let (child, _) = replace_message(&mut client, &sid, "main", old, "edited turn").await;
    source.idle(&child).await.unwrap();
    let edited = source.line(&child).unwrap().service::<Prompt>().unwrap();
    let child_events = history(&source, &child).await;
    assert!(!last_requested_text(&child_events).contains(marker));
    assert!(!snapshot(&edited).entries.contains_key(&key));
    let inputs = child_events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::PromptChanged(data)
                if data.changes.iter().any(|item| {
                    matches!(item, dim_agent_types::PromptChange::Set { entry }
                        if entry.source == target.source)
                }) =>
            {
                Some(&data.inputs)
            }
            _ => None,
        })
        .expect("the change is inside the inherited prefix");
    assert!(!inputs.is_empty());
    assert!(!child_events.iter().any(|event| {
        matches!(&event.kind, EventKind::InputConsumed(d) if inputs.contains(&d.input_id))
    }));
    let fid = review2_fork_line(&mut client, &sid, &child, source.sequence(&child).unwrap()).await;
    let copy = agent.get_session(&fid).unwrap();
    let root = copy.line("main").unwrap().service::<Prompt>().unwrap();
    let copied_before = snapshot(&root).entries.get(&key).cloned();
    let child_outcome = edited.configure(change.clone()).await.unwrap();
    let copy_outcome = root.configure(change).await.unwrap();
    turn_on(&mut client, &sid, &child, "continue").await;
    turn_on(&mut client, &fid, "main", "continue").await;
    let original = last_requested_text(&history(&source, &child).await);
    let copied = last_requested_text(&history(&copy, "main").await);
    server.shutdown();
    server.join().await.unwrap();
    assert!(original.contains(marker), "{original}");
    assert!(
        copied.contains(marker),
        "missing rule, prior entry {copied_before:?}, child {child_outcome:?}, fork {copy_outcome:?}, request {copied}"
    );
    assert_eq!(child_outcome, copy_outcome);
    assert!(copied_before.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review2_fork_again_at_the_second_prompt_batch_end() {
    use dim_agent_capabilities::prompt::Prompt;
    use dim_agent_types::PromptDelivery;

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    let line = source.line("main").unwrap();
    let prompt = line.service::<Prompt>().unwrap();
    for body in ["review2-first", "review2-second"] {
        prompt
            .configure(review2_prompt(
                "review2-system",
                body,
                PromptDelivery::System,
            ))
            .await
            .unwrap();
    }
    let original = history(&source, "main").await;
    let second = original
        .iter()
        .filter(|event| matches!(&event.kind, EventKind::PromptChanged(_)))
        .nth(1)
        .expect("two prompt changes");
    let original_cut = line.timeline().batch_end_at(second.sequence).await.unwrap();
    assert_ok(&fork(&mut client, &sid, original_cut).await);
    turn_on(&mut client, &sid, "main", "retained question").await;
    let old = turn_on(&mut client, &sid, "main", "discarded question").await;
    let (child, _) = replace_message(&mut client, &sid, "main", old, "edited question").await;
    source.idle(&child).await.unwrap();
    let fid = review2_fork_line(&mut client, &sid, &child, source.sequence(&child).unwrap()).await;
    let copy = agent.get_session(&fid).unwrap();
    let root = copy.line("main").unwrap();
    let events = history(&copy, "main").await;
    let copied = events.iter().find(|event| event.id == second.id).unwrap();
    let cut = root.timeline().batch_end_at(copied.sequence).await.unwrap();
    root.batch_end(cut).await.unwrap();
    let recovered = events
        .iter()
        .find(|event| {
            event.sequence > copied.sequence && event.kind.key() == "prompt-state/recovered"
        })
        .expect("recovery after the second change");
    assert_ok(&fork(&mut client, &fid, recovered.sequence).await);
    let reply = fork(&mut client, &fid, cut).await;
    server.shutdown();
    server.join().await.unwrap();
    assert_ok(&reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_copy_notices_an_expired_rule_once_when_it_first_opens() {
    use dim_agent_capabilities::{history::project_batch, prompt::Prompt};
    use dim_agent_types::{
        ContextScopeData, ContextScopeStatus, InputBlock, PromptDelivery, PromptScope,
    };

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    let line = source.line("main").unwrap();
    let scope = PromptScope::Task {
        timeline: "main".into(),
        id: "review2-task".into(),
    };
    let transition = |status| {
        line.timeline()
            .append(
                EventKind::ContextScope(ContextScopeData {
                    scope: scope.clone(),
                    status,
                })
                .into(),
            )
            .unwrap()
            .sequence
    };
    let prompt = line.service::<Prompt>().unwrap();
    prompt
        .configure(review2_prompt(
            "review2-system",
            "baseline",
            PromptDelivery::System,
        ))
        .await
        .unwrap();
    line.reached(transition(ContextScopeStatus::Started))
        .await
        .unwrap();
    let mut change = review2_prompt("review2-scoped", "while active", PromptDelivery::Context);
    change.sources[0].target.scope = scope.clone();
    change.sources[0].entry.as_mut().unwrap().scope = scope.clone();
    prompt.configure(change).await.unwrap();
    turn_on(&mut client, &sid, "main", "adopt rule").await;
    line.reached(transition(ContextScopeStatus::Ended))
        .await
        .unwrap();
    turn_on(&mut client, &sid, "main", "consume expiry").await;
    let old = turn_on(&mut client, &sid, "main", "discarded question").await;
    let (child, _) = replace_message(&mut client, &sid, "main", old, "edited question").await;
    source.idle(&child).await.unwrap();
    let expiries = |events: &[Arc<AgentEvent>]| {
        events
            .iter()
            .filter_map(|event| {
                matches!(&event.kind, EventKind::InputMessage(data)
                if data.blocks.iter().any(|block| {
                    matches!(block, InputBlock::Raw { text, retire: true, .. }
                        if text.contains("review2-scoped") && text.contains("expired"))
                }))
                .then_some(event.sequence)
            })
            .collect::<Vec<_>>()
    };
    let delivered = |events: &[Arc<AgentEvent>]| {
        project_batch(events, None, "main")
            .unwrap()
            .state
            .delivered
            .into_iter()
            .filter(|entry| entry.key.contains("review2-scoped"))
            .map(|entry| entry.key)
            .collect::<Vec<_>>()
    };
    assert_eq!(expiries(&history(&source, &child).await).len(), 1);
    let fid = review2_fork_line(&mut client, &sid, &child, source.sequence(&child).unwrap()).await;
    let copy = agent.get_session(&fid).unwrap();
    turn_on(&mut client, &fid, "main", "continue").await;
    let copied = history(&copy, "main").await;
    let sent = last_requested_text(&copied);
    assert_eq!(
        expiries(&copied).len(),
        2,
        "the copy keeps the source notice and sends one more when it first opens"
    );
    assert!(
        delivered(&copied).is_empty(),
        "the retired rule stays in the prompt state: {:?}",
        delivered(&copied)
    );
    assert!(sent.contains("op=\"expired\""), "{sent}");
    drop(client);
    drop(copy);
    drop(source);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":fid})).await);
    let reopened = agent.get_session(&fid).unwrap();
    turn_on(&mut client, &fid, "main", "continue again").await;
    let events = history(&reopened, "main").await;
    let sent = last_requested_text(&events);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        expiries(&events).len(),
        2,
        "reopening the copy sent the expiry notice again"
    );
    assert!(
        delivered(&events).is_empty(),
        "the retired rule came back: {:?}",
        delivered(&events)
    );
    assert!(sent.contains("op=\"expired\""), "{sent}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review2_compacted_copy_with_prompt_changes_survives_earlier_edits() {
    use dim_agent_capabilities::prompt::Prompt;
    use dim_agent_types::PromptDelivery;

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    let first = format!("first-turn-marker {}", "x".repeat(4000));
    turn_on(&mut client, &sid, "main", &first).await;
    let old = turn_on(&mut client, &sid, "main", "discarded-turn").await;
    let (child, _) = replace_message(&mut client, &sid, "main", old, "replacement-marker").await;
    source.idle(&child).await.unwrap();
    let prompt = source.line(&child).unwrap().service::<Prompt>().unwrap();
    for body in ["first-system", "second-system", "latest-system"] {
        prompt
            .configure(review2_prompt(
                "review2-system",
                body,
                PromptDelivery::System,
            ))
            .await
            .unwrap();
    }
    let scope = dim_agent_types::PromptScope::Branch {
        timeline: child.clone(),
    };
    let mut state = review2_prompt("review2-state", "child-scoped-state", PromptDelivery::State);
    state.sources[0].target.scope = scope.clone();
    state.sources[0].entry.as_mut().unwrap().scope = scope;
    prompt.configure(state).await.unwrap();
    drop(prompt);
    turn_on(&mut client, &sid, &child, "third-turn-marker").await;
    let compact = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":sid,"branchId":child}),
        )
        .await;
    assert_eq!(compact["result"]["status"], "completed", "{compact}");
    turn_on(&mut client, &sid, &child, "old-after-summary").await;
    let originals = branch_events(&source, &child, ..).await.unwrap();
    let fid = review2_fork_line(&mut client, &sid, &child, source.sequence(&child).unwrap()).await;
    let copy = agent.get_session(&fid).unwrap();
    let copied = history(&copy, "main").await;
    let raw_keys = |events: &[Arc<AgentEvent>]| -> Vec<String> {
        events
            .iter()
            .flat_map(|event| match &event.kind {
                EventKind::InputMessage(data) => data
                    .blocks
                    .iter()
                    .filter_map(|block| match block {
                        dim_agent_types::InputBlock::Raw { key: Some(key), .. } => {
                            Some(key.clone())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
                _ => vec![],
            })
            .collect()
    };
    let original_keys = raw_keys(&originals);
    assert!(
        original_keys.iter().any(|key| key.contains(&child)),
        "{original_keys:?}"
    );
    let copied_keys = raw_keys(&copied);
    assert!(
        copied_keys.iter().all(|key| !key.contains(&child)),
        "{copied_keys:?}"
    );
    assert!(
        copied_keys
            .iter()
            .any(|key| key.contains("\"timeline\":\"main\"")),
        "{copied_keys:?}"
    );
    let remapped = |seq: u64| {
        let original = originals.iter().find(|e| e.sequence == seq)?;
        copied
            .iter()
            .find(|e| e.id == original.id)
            .map(|e| e.sequence)
    };
    let mut saw_compaction = false;
    let mut checked_prepare = false;
    for event in &originals {
        let Some(new) = copied.iter().find(|e| e.id == event.id) else {
            continue;
        };
        match (&event.kind, &new.kind) {
            (EventKind::ContextPrepare(a), EventKind::ContextPrepare(b)) => {
                if let Some(mapped) = remapped(a.through) {
                    assert_eq!(b.through, mapped);
                    checked_prepare = true;
                }
            }
            (EventKind::ContextCompaction(a), EventKind::ContextCompaction(b)) => {
                let start = remapped(a.start.unwrap()).unwrap();
                assert_eq!(b.start, Some(start));
                if let Some(command) = a.command {
                    assert_eq!(b.command, Some(remapped(command).unwrap()));
                }
                if let Some(mapped) = remapped(a.through) {
                    assert_eq!(b.through, mapped);
                }
                saw_compaction = true;
            }
            _ => {}
        }
    }
    assert!(saw_compaction && checked_prepare);
    let edit_at = copied
        .iter()
        .find(|event| input_text(event) == Some("old-after-summary"))
        .unwrap()
        .sequence;
    drop(client);
    drop(copy);
    drop(source);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":fid})).await);
    let copy = agent.get_session(&fid).unwrap();
    turn_on(&mut client, &fid, "main", "later question").await;
    let (edited, _) =
        replace_message(&mut client, &fid, "main", edit_at, "new-after-summary").await;
    copy.idle(&edited).await.unwrap();
    let again =
        review2_fork_line(&mut client, &fid, &edited, copy.sequence(&edited).unwrap()).await;
    turn_on(&mut client, &again, "main", "after second fork").await;
    let session = agent.get_session(&again).unwrap();
    let events = history(&session, "main").await;
    let sent = last_requested_text(&events);
    let system = serde_json::to_string(&last_request(&events).system).unwrap();
    server.shutdown();
    server.join().await.unwrap();
    assert!(system.contains("latest-system"), "{system}");
    for text in [
        COMPACTION_SUMMARY,
        "replacement-marker",
        "third-turn-marker",
        "new-after-summary",
    ] {
        assert!(sent.contains(text), "{sent}");
    }
    for text in [
        "first-turn-marker",
        "discarded-turn",
        "old-after-summary",
        "later question",
    ] {
        assert!(!sent.contains(text), "{sent}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review2_undelivered_change_keeps_system_and_drops_non_system() {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure, PromptSourceAdoption, snapshot};
    use dim_agent_types::{PromptDelivery, PromptScope};

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client
        .rpc("session.create", create(json!(["branch", "wait"])))
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let source = agent.get_session(&sid).unwrap();
    let prompt = source.line("main").unwrap().service::<Prompt>().unwrap();
    let scope = PromptScope::Branch {
        timeline: "main".into(),
    };
    let target = |name: &str| PromptSourceTarget {
        source: name.into(),
        scope: scope.clone(),
    };
    let entry = |name: &str, body: &str, delivery| PromptEntry {
        source: name.into(),
        version: body.into(),
        body: body.into(),
        scope: scope.clone(),
        delivery,
        order: 0,
    };
    prompt
        .configure(PromptConfigure {
            sources: vec![
                PromptSourceAdoption {
                    target: target("review2-system"),
                    entry: Some(entry("review2-system", "baseline", PromptDelivery::System)),
                    version: None,
                },
                PromptSourceAdoption {
                    target: target("review2-kept"),
                    entry: Some(entry("review2-kept", "kept-rule", PromptDelivery::Context)),
                    version: None,
                },
            ],
            ..Default::default()
        })
        .await
        .unwrap();
    turn_on(&mut client, &sid, "main", "deliver the kept rule").await;
    let marker = "review2-must-not-leak";
    prompt
        .configure(PromptConfigure {
            sources: vec![
                PromptSourceAdoption {
                    target: target("review2-system"),
                    entry: Some(entry(
                        "review2-system",
                        "baseline-2",
                        PromptDelivery::System,
                    )),
                    version: None,
                },
                PromptSourceAdoption {
                    target: target("review2-kept"),
                    entry: None,
                    version: None,
                },
                PromptSourceAdoption {
                    target: target("review2-rule"),
                    entry: Some(entry("review2-rule", marker, PromptDelivery::Context)),
                    version: None,
                },
            ],
            ..Default::default()
        })
        .await
        .unwrap();
    let change = history(&source, "main")
        .await
        .into_iter()
        .find(|event| {
            matches!(&event.kind, EventKind::PromptChanged(data)
            if data.changes.iter().any(|item| {
                matches!(item, dim_agent_types::PromptChange::Set { entry }
                    if entry.source == "review2-rule")
            }))
        })
        .expect("the mixed change");
    let cut = source
        .line("main")
        .unwrap()
        .timeline()
        .batch_end_at(change.sequence)
        .await
        .unwrap();
    let opened = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":sid,"parentBranchId":"main","at":cut,"prompt":"edited"}),
        )
        .await;
    assert_ok(&opened);
    let child = opened["result"]["branch"]["branchId"].as_str().unwrap();
    source.idle(child).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":sid,"branchId":child}),
            )
            .await,
    );
    let fid = review2_fork_line(&mut client, &sid, child, source.sequence(child).unwrap()).await;
    let copy = agent.get_session(&fid).unwrap();
    let root = copy.line("main").unwrap().service::<Prompt>().unwrap();
    let copied = snapshot(&root);
    server.shutdown();
    server.join().await.unwrap();
    let body = |name: &str| {
        copied
            .entries
            .iter()
            .find_map(|((source, _), entry)| (source == name).then(|| entry.body.clone()))
    };
    assert_eq!(body("review2-system").as_deref(), Some("baseline-2"));
    assert_eq!(body("review2-kept").as_deref(), Some("kept-rule"));
    assert_eq!(body("review2-rule"), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review2_an_externalized_change_keeps_only_its_system_entry() {
    use dim_agent_capabilities::prompt::Prompt;
    use dim_agent_types::PromptDelivery;

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client
        .rpc("session.create", create(json!(["branch", "wait"])))
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let source = agent.get_session(&sid).unwrap();
    let line = source.line("main").unwrap();
    let prompt = line.service::<Prompt>().unwrap();
    prompt
        .configure(review2_prompt(
            "review2-system",
            "baseline",
            PromptDelivery::System,
        ))
        .await
        .unwrap();
    let thread = format!("review2-big {}", "x".repeat(6000));
    let mut change = review2_prompt("review2-large", &thread, PromptDelivery::Context);
    change
        .sources
        .extend(review2_prompt("review2-system", "baseline-2", PromptDelivery::System).sources);
    prompt.configure(change).await.unwrap();
    let original = history(&source, "main").await;
    let change = original
        .iter()
        .find(|event| {
            matches!(&event.kind, EventKind::PromptChanged(data)
            if data.changes.iter().any(|item| {
                matches!(item, dim_agent_types::PromptChange::Set { entry }
                    if entry.source == "review2-large")
            }))
        })
        .expect("the large change");
    let cut = line.timeline().batch_end_at(change.sequence).await.unwrap();
    let opened = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":sid,"parentBranchId":"main","at":cut,"prompt":"edited"}),
        )
        .await;
    assert_ok(&opened);
    let child = opened["result"]["branch"]["branchId"].as_str().unwrap();
    source.idle(child).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":sid,"branchId":child}),
            )
            .await,
    );
    let fid = review2_fork_line(&mut client, &sid, child, source.sequence(child).unwrap()).await;
    let copy = agent.get_session(&fid).unwrap();
    let retained = history(&copy, "main")
        .await
        .into_iter()
        .find(|event| {
            matches!(&event.kind, EventKind::PromptChanged(data)
            if data.changes.iter().any(|item| {
                matches!(item, dim_agent_types::PromptChange::Set { entry }
                    if entry.source == "review2-system" && entry.body == "baseline-2")
            }))
        })
        .expect("the retained system entry");
    let EventKind::PromptChanged(data) = &retained.kind else {
        unreachable!()
    };
    assert_eq!(data.changes.len(), 1, "{data:?}");
    let dim_agent_types::PromptChange::Set { entry } = &data.changes[0] else {
        panic!("the system entry is a set")
    };
    assert_eq!(entry.source, "review2-system");
    assert_eq!(entry.body, "baseline-2");
    assert!(data.inputs.is_empty());
    let recovered = history(&copy, "main")
        .await
        .into_iter()
        .find(|event| {
            event.sequence > retained.sequence && event.kind.key() == "prompt-state/recovered"
        })
        .expect("the recovery record");
    let EventKind::Extension(extension) = &recovered.kind else {
        unreachable!()
    };
    let entries = extension.data()["state"]["entries"].as_array().unwrap();
    let system = entries
        .iter()
        .find(|entry| entry["source"] == "review2-system")
        .expect("the system entry reference");
    assert_eq!(system["element_index"], 0);
    let source_arrays: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM timeline_array_elements WHERE session_id=?1",
            [&sid],
            |row| row.get(0),
        )
        .unwrap();
    assert!(source_arrays > 0, "the source change is externalized");
    let fork_arrays: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM timeline_array_elements WHERE session_id=?1",
            [&fid],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(fork_arrays, 0, "the trimmed change is inlined");
    drop(client);
    drop(copy);
    drop(source);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":fid})).await);
    let copy = agent.get_session(&fid).unwrap();
    turn_on(&mut client, &fid, "main", "continue").await;
    let events = history(&copy, "main").await;
    let sent = last_requested_text(&events);
    let system = serde_json::to_string(&last_request(&events).system).unwrap();
    assert!(system.contains("baseline-2"), "{system}");
    assert!(!sent.contains("review2-big"), "{sent}");
    let prompt = copy.line("main").unwrap().service::<Prompt>().unwrap();
    prompt
        .configure(review2_prompt(
            "review2-large",
            &format!("review2-big {}", "y".repeat(6000)),
            PromptDelivery::Context,
        ))
        .await
        .unwrap();
    turn_on(&mut client, &fid, "main", "after the rule").await;
    let events = history(&copy, "main").await;
    let sent = last_requested_text(&events);
    server.shutdown();
    server.join().await.unwrap();
    assert!(sent.contains("review2-big"), "{sent}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_copy_clears_a_rule_retired_on_a_later_segment() {
    use dim_agent_capabilities::{history::project_batch, prompt::Prompt};
    use dim_agent_types::{PromptDelivery, PromptScope};

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    turn_on(&mut client, &sid, "main", "keep").await;
    let old = turn_on(&mut client, &sid, "main", "old question").await;
    let (a, _) = replace_message(&mut client, &sid, "main", old, "first edit").await;
    source.idle(&a).await.unwrap();
    let scope = PromptScope::Branch {
        timeline: a.clone(),
    };
    let mut rule = review2_prompt("retired-rule", "temporary value", PromptDelivery::State);
    rule.sources[0].target.scope = scope.clone();
    rule.sources[0].entry.as_mut().unwrap().scope = scope;
    let active = |events: &[Arc<AgentEvent>]| {
        project_batch(events, None, "main")
            .unwrap()
            .state
            .delivered
            .iter()
            .any(|entry| entry.key.contains("retired-rule"))
    };
    let first = source.line(&a).unwrap().service::<Prompt>().unwrap();
    first.configure(rule.clone()).await.unwrap();
    turn_on(&mut client, &sid, &a, "consume value").await;
    assert!(active(&history(&source, &a).await));
    let old = turn_on(&mut client, &sid, &a, "later question").await;
    let (b, _) = replace_message(&mut client, &sid, &a, old, "second edit").await;
    source.idle(&b).await.unwrap();
    let second = source.line(&b).unwrap().service::<Prompt>().unwrap();
    rule.sources[0].entry = None;
    second.configure(rule).await.unwrap();
    turn_on(&mut client, &sid, &b, "consume retirement").await;
    assert!(!active(&history(&source, &b).await));
    let fid = review2_fork_line(&mut client, &sid, &b, source.sequence(&b).unwrap()).await;
    let copy = agent.get_session(&fid).unwrap();
    let copied = active(&history(&copy, "main").await);
    let exported = client
        .rpc("session.export", json!({"sessionId":sid,"branchId":b}))
        .await;
    assert_ok(&exported);
    let portable: Vec<AgentEvent> =
        serde_json::from_value(exported["result"]["archive"]["events"].clone()).unwrap();
    let portable = active(&portable.into_iter().map(Arc::new).collect::<Vec<_>>());
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        (copied, portable),
        (false, false),
        "the retired rule survived in a baseline"
    );
}

async fn expire_a_task_rule(client: &mut Client, source: &Session) -> u64 {
    use dim_agent_capabilities::prompt::Prompt;
    use dim_agent_types::{ContextScopeData, ContextScopeStatus, PromptDelivery, PromptScope};

    let line = source.line("main").unwrap();
    let scope = PromptScope::Task {
        timeline: "main".into(),
        id: "expiry-task".into(),
    };
    let transition = |status| {
        line.timeline()
            .append(
                EventKind::ContextScope(ContextScopeData {
                    scope: scope.clone(),
                    status,
                })
                .into(),
            )
            .unwrap()
            .sequence
    };
    let prompt = line.service::<Prompt>().unwrap();
    prompt
        .configure(review2_prompt(
            "expiry-baseline",
            "baseline",
            PromptDelivery::System,
        ))
        .await
        .unwrap();
    line.reached(transition(ContextScopeStatus::Started))
        .await
        .unwrap();
    let mut rule = review2_prompt("expiry-rule", "while active", PromptDelivery::Context);
    rule.sources[0].target.scope = scope.clone();
    rule.sources[0].entry.as_mut().unwrap().scope = scope.clone();
    prompt.configure(rule).await.unwrap();
    turn_on(client, source.id(), "main", "consume rule").await;
    let ended = transition(ContextScopeStatus::Ended);
    line.reached(ended).await.unwrap();
    turn_on(client, source.id(), "main", "consume retirement").await;
    let events = history(source, "main").await;
    assert_eq!(expiry_notices(&events).len(), 1);
    assert!(expiry_notices(&events)[0] > ended);
    ended
}

fn expiry_notices(events: &[Arc<AgentEvent>]) -> Vec<u64> {
    rule_notices(events, "expiry-rule")
}

fn rule_notices(events: &[Arc<AgentEvent>], rule: &str) -> Vec<u64> {
    events
        .iter()
        .filter_map(|event| {
            let EventKind::InputMessage(data) = &event.kind else {
                return None;
            };
            data.blocks
                .iter()
                .any(|block| {
                    matches!(block, dim_agent_types::InputBlock::Raw { text, retire: true, .. }
                if text.contains(rule) && text.contains("expired"))
                })
                .then_some(event.sequence)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_portable_cut_before_an_expiry_notice_keeps_it() {
    use dim_agent_capabilities::history::project_batch;

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    let end = expire_a_task_rule(&mut client, &source).await;
    let mut results = Vec::new();
    for cut in [end, source.sequence("main").unwrap()] {
        let export = client
            .rpc("session.export", json!({"sessionId":sid,"throughSeq":cut}))
            .await;
        assert_ok(&export);
        let import = client
            .rpc(
                "session.import",
                json!({"cwd":std::env::temp_dir(),"archive":export["result"]["archive"]}),
            )
            .await;
        assert_ok(&import);
        let id = import["result"]["sessionId"].as_str().unwrap();
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        turn_on(&mut client, id, "main", "continue").await;
        let copy = agent.get_session(id).unwrap();
        let events = history(&copy, "main").await;
        let active = project_batch(&events, None, "main")
            .unwrap()
            .state
            .delivered
            .iter()
            .any(|entry| entry.key.contains("expiry-rule"));
        results.push((expiry_notices(&events).len(), active));
    }
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        results,
        vec![(1, false), (2, false)],
        "a full archive keeps the duplicate notification that main also sends"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_edits_and_forks_keep_one_recovery_record_per_change() {
    use dim_agent_capabilities::prompt::Prompt;
    use dim_agent_types::PromptDelivery;

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let mut sid = session(&mut client).await;
    let mut counts = Vec::new();
    for round in 0..3 {
        let source = agent.get_session(&sid).unwrap();
        source
            .line("main")
            .unwrap()
            .service::<Prompt>()
            .unwrap()
            .configure(review2_prompt(
                "repeat-rule",
                &format!("value {round}"),
                PromptDelivery::Context,
            ))
            .await
            .unwrap();
        let old = turn_on(&mut client, &sid, "main", "question").await;
        let (child, _) = replace_message(&mut client, &sid, "main", old, "edit").await;
        source.idle(&child).await.unwrap();
        let fid =
            review2_fork_line(&mut client, &sid, &child, source.sequence(&child).unwrap()).await;
        let copy = agent.get_session(&fid).unwrap();
        let events = history(&copy, "main").await;
        let records = events
            .iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::Extension(extension)
                    if extension.key() == "prompt-state/recovered")
            })
            .count();
        let changes = events
            .iter()
            .filter(|event| matches!(&event.kind, EventKind::PromptChanged(_)))
            .count();
        counts.push((records, changes));
        sid = fid;
    }
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        counts.iter().all(|(records, changes)| records == changes),
        "recovery records accumulated across edits and forks: {counts:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fork_prefers_session_closed_over_cut_read_errors() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut closer = Client::new_version(&server, false, 3).await;
    let sid = session(&mut client).await;
    turn(&mut client, &sid, "ready").await;
    let source = agent.get_session(&sid).unwrap();
    let at = source.sequence("main").unwrap();
    let mut held = dim_agent_runtime::testing::hold_close(&sid, "main");
    let close = closer
        .send("session.close", json!({"sessionId": sid}))
        .await;
    tokio::time::timeout(FLOW_GUARD, held.arrived())
        .await
        .expect("the root entered Closing");
    assert!(source.is_closing());
    let future = fork(&mut client, &sid, dim_agent_types::JS_MAX_SAFE_INTEGER).await;
    server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap()
        .timeline_diagnostics()
        .fail_query_at(at, rusqlite::Error::QueryReturnedNoRows);
    let missing = fork(&mut client, &sid, at).await;
    held.release();
    assert_ok(&closer.response_with_timeout(close, FLOW_GUARD).await);
    server.shutdown();
    server.join().await.unwrap();

    for reply in [future, missing] {
        assert_eq!(reply["error"]["code"], -32000, "{reply}");
        assert_eq!(
            error(&reply),
            ("session_closed".to_owned(), format!("{sid} is closed")),
            "{reply}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branch_creation_preserves_errors_before_cut_validation() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut params = create(json!(["wait", "branch"]));
    params["interactive"] = json!(false);
    let sid = forked(&client.rpc("session.create", params).await);
    turn(&mut client, &sid, "ready").await;
    let head = agent.get_session(&sid).unwrap().sequence("main").unwrap();
    let child = branch(&mut client, &sid, head, "temporary parent").await;
    for method in ["session.idle", "session.branch_end"] {
        assert_ok(
            &client
                .rpc(method, json!({"sessionId": sid, "branchId": child}))
                .await,
        );
    }
    let at = dim_agent_types::JS_MAX_SAFE_INTEGER;
    let ended = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": sid, "parentBranchId": child, "at": at, "prompt": "new"}),
        )
        .await;
    let blank = json!({"sessionId": sid, "parentBranchId": "main", "at": at, "prompt": " "});
    let unkeyed = client.rpc("session.branch_create", blank.clone()).await;
    let mut keyed = blank;
    keyed["creationKey"] = json!("11111111-1111-4111-8111-111111111111");
    let keyed = client.rpc("session.branch_create", keyed).await;
    server.shutdown();
    server.join().await.unwrap();

    assert_eq!(ended["error"]["code"], -32000, "{ended}");
    assert_eq!(
        error(&ended),
        (
            "branch_ended".to_owned(),
            format!("branch has ended: {child}")
        ),
        "{ended}"
    );
    for reply in [unkeyed, keyed] {
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert_eq!(
            error(&reply),
            (
                "invalid_params".to_owned(),
                "Branch prompt must not be empty".to_owned()
            ),
            "{reply}"
        );
    }
}

fn attachment_config(store: &Store) -> ServerConfig {
    ServerConfig {
        target_home: Some(store.0.clone()),
        database_path: None,
        ..store.config()
    }
}

pub(super) async fn attachment_server(store: &Store) -> (RunningServer, dim_agent_runtime::Agent) {
    launch_with(
        Arc::new(MockTools),
        attachment_config(store),
        dim_agent_attachments::install,
    )
    .await
}

pub(super) async fn put_attachment(
    client: &mut Client,
    session: &str,
    name: &str,
    text: &str,
) -> Value {
    let put = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session, "name": name, "text": text}),
        )
        .await;
    assert_ok(&put);
    json!({
        "type": "attachment",
        "fileId": put["result"]["attachmentId"],
        "name": name,
        "bytes": put["result"]["bytes"],
        "text": "[file]"
    })
}

pub(super) async fn rewritten_queue_batch(
    client: &mut Client,
    session: &str,
    branch: &str,
    tool: &str,
    started: impl std::future::Future<Output = ()>,
) -> (u64, u64) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":branch,"text":tool}),
            )
            .await,
    );
    started.await;
    let first = client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"branchId":branch,"mode":"queue","text":"queued first"}),
        )
        .await;
    assert_ok(&first);
    let first_id = first["result"]["event"]["id"].clone();
    let file = put_attachment(client, session, "notes.txt", "uploaded notes").await;
    let second = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session, "branchId": branch, "mode": "queue",
                "user": {"content": [
                    json!({"type":"text","text":"queued second with a file"}), file
                ]}
            }),
        )
        .await;
    assert_ok(&second);
    let updated = client
        .rpc(
            "session.input.update",
            json!({
                "sessionId": session, "branchId": branch, "inputId": first_id,
                "user": {"content": [{"type":"text","text":"rewritten first"}]}
            }),
        )
        .await;
    assert_eq!(updated["result"]["status"], "updated", "{updated}");
    let message = updated["result"]["sequence"].as_u64().unwrap();
    (message, message + 1)
}

pub(super) async fn import_image(client: &mut Client, session: &str) -> Value {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dot.png");
    std::fs::write(
        &path,
        STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC")
            .unwrap(),
    )
    .unwrap();
    let imported = client
        .rpc(
            "attachment.import",
            json!({"sessionId": session, "path": path, "image": true}),
        )
        .await;
    assert_ok(&imported);
    imported["result"]["image"].clone()
}

pub(super) async fn submit_blocks(
    client: &mut Client,
    session: &str,
    branch: &str,
    content: Vec<Value>,
) -> (String, u64) {
    let sent = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": branch, "user": {"content": content}}),
        )
        .await;
    assert_ok(&sent);
    (
        sent["result"]["event"]["id"].as_str().unwrap().to_owned(),
        sent["result"]["event"]["sequence"].as_u64().unwrap(),
    )
}

pub(super) async fn settle(client: &mut Client, session: &str, branch: &str) {
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": session, "branchId": branch}),
            )
            .await,
    );
}

pub(super) fn attachment_companion(
    events: &[Arc<AgentEvent>],
    input_id: &str,
) -> Option<Arc<AgentEvent>> {
    events
        .iter()
        .find(|event| match &event.kind {
            EventKind::Extension(extension) if extension.key() == "attachments/referenced" => {
                serde_json::from_value::<dim_agent_types::ReferencedAttachments>(
                    extension.data().clone(),
                )
                .is_ok_and(|refs| refs.input_id == input_id)
            }
            _ => false,
        })
        .cloned()
}

pub(super) fn events_json(events: &[Arc<AgentEvent>]) -> String {
    let kinds: Vec<&EventKind> = events.iter().map(|event| &event.kind).collect();
    serde_json::to_string(&kinds).unwrap()
}

fn assert_fork_excludes(
    events: &[Arc<AgentEvent>],
    message: &str,
    file: Option<&Value>,
    prefix: &str,
) {
    let json = events_json(events);
    assert!(json.contains(prefix), "the fork keeps the prefix: {json}");
    assert!(
        events.iter().all(|event| event.id != message),
        "the fork keeps the message out"
    );
    assert!(
        attachment_companion(events, message).is_none(),
        "the fork keeps the attachment record out"
    );
    if let Some(file) = file {
        let file_id = file["fileId"].as_str().unwrap();
        assert!(
            !json.contains(file_id),
            "the fork holds no event that names the file: {file_id}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forking_before_file_paste_image_or_plain_messages_copies_the_prefix_only() {
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    turn(&mut client, &sid, "prefix before every cut").await;
    let source = agent.get_session(&sid).unwrap();

    let upload = put_attachment(&mut client, &sid, "notes.txt", "uploaded notes").await;
    let (upload_id, upload_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![
            json!({"type":"text","text":"message with an upload"}),
            upload.clone(),
        ],
    )
    .await;
    settle(&mut client, &sid, "main").await;

    let long_paste = "pasted line\n".repeat(4096);
    let paste = put_attachment(&mut client, &sid, "paste.txt", &long_paste).await;
    let (paste_id, paste_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![
            json!({"type":"text","text":"message with a long paste"}),
            paste.clone(),
        ],
    )
    .await;
    settle(&mut client, &sid, "main").await;

    let image = import_image(&mut client, &sid).await;
    let (image_id, image_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![json!({"type":"image","source": image})],
    )
    .await;
    settle(&mut client, &sid, "main").await;

    let (plain_id, plain_seq) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![json!({"type":"text","text":"message without a file"})],
    )
    .await;
    settle(&mut client, &sid, "main").await;

    assert!(
        attachment_companion(&history(&source, "main").await, &image_id).is_none(),
        "an image-only message stores no attachment companion"
    );
    let cases = [
        (upload_id, upload_seq, upload_seq - 2, Some(&upload)),
        (paste_id, paste_seq, paste_seq - 2, Some(&paste)),
        (image_id, image_seq, image_seq - 1, None),
        (plain_id, plain_seq, plain_seq - 1, None),
    ];
    for (id, sequence, cut, file) in cases {
        let reply = fork(&mut client, &sid, sequence - 1).await;
        let fid = forked(&reply);
        let copy = agent.get_session(&fid).unwrap();
        copy.idle("main").await.unwrap();
        let copied = history(&copy, "main").await;
        let prefix = chain_events(&source, "main", ..=cut).await.unwrap();
        assert_eq!(
            copied[..cut as usize]
                .iter()
                .map(|event| event.id.clone())
                .collect::<Vec<_>>(),
            prefix
                .iter()
                .map(|event| event.id.clone())
                .collect::<Vec<_>>(),
            "the fork copies exactly the prefix through {cut}"
        );
        assert_fork_excludes(&copied, &id, file, "prefix before every cut");
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_fork_resolves_the_position_before_a_file_message() {
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let sid = session(&mut client).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    turn(&mut client, &sid, "prefix before the file").await;
    let upload = put_attachment(&mut client, &sid, "notes.txt", "uploaded notes").await;
    let (message, sequence) = submit_blocks(
        &mut client,
        &sid,
        "main",
        vec![
            json!({"type":"text","text":"resolve before me"}),
            upload.clone(),
        ],
    )
    .await;
    settle(&mut client, &sid, "main").await;
    let point = client
        .rpc(
            "session.fork.resolve",
            json!({"sessionId":sid,"branchId":"main","anchor":{"kind":"user","id":message}}),
        )
        .await;
    assert_ok(&point);
    assert_eq!(point["result"]["at"], sequence - 2, "{point}");
    let reply = fork(&mut client, &sid, point["result"]["at"].as_u64().unwrap()).await;
    let fid = forked(&reply);
    let copy = agent.get_session(&fid).unwrap();
    copy.idle("main").await.unwrap();
    assert_fork_excludes(
        &history(&copy, "main").await,
        &message,
        Some(&upload),
        "prefix before the file",
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forking_inside_another_batch_keeps_the_existing_refusal() {
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    turn(&mut client, &sid, "prefix before the held turn").await;
    let source = agent.get_session(&sid).unwrap();
    let (message, companion) = rewritten_queue_batch(
        &mut client,
        &sid,
        "main",
        "tool:wait {\"millis\":60000}",
        async {},
    )
    .await;
    let events = history(&source, "main").await;
    let event = |sequence| {
        events
            .iter()
            .find(|event| event.sequence == sequence)
            .unwrap()
    };
    assert!(matches!(
        &event(companion).kind,
        EventKind::Extension(extension) if extension.key() == "attachments/referenced"
    ));
    assert!(matches!(
        &event(companion + 1).kind,
        EventKind::InputMessage(_)
    ));
    for (position, named) in [(message, message), (companion, message)] {
        let (code, error) = error(&fork(&mut client, &sid, position).await);
        assert_eq!(code, "session_invalid_input", "{error}");
        assert!(
            error.contains(&format!("sequence {named} is inside an atomic batch")),
            "{error}"
        );
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_file_shell_and_injected_inputs_are_not_stepped_back() {
    use dim_agent_types::{InputBlock, InputMessageData};
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, &["session.fork.resolve"]).await;
    let sid = session(&mut client).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    turn(&mut client, &sid, "prefix before the queued file").await;
    let source = agent.get_session(&sid).unwrap();

    let queued = put_attachment(&mut client, &sid, "notes.txt", "uploaded notes").await;
    let sent = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": sid, "branchId": "main", "mode": "queue",
                "user": {"content": [json!({"type":"text","text":"queued file message"}), queued.clone()]}
            }),
        )
        .await;
    assert_ok(&sent);
    let queued_id = sent["result"]["event"]["id"].as_str().unwrap().to_owned();
    let queued_sequence = sent["result"]["event"]["sequence"].as_u64().unwrap();
    settle(&mut client, &sid, "main").await;
    let reply = fork(&mut client, &sid, queued_sequence - 1).await;
    let fid = forked(&reply);
    let copy = agent.get_session(&fid).unwrap();
    copy.idle("main").await.unwrap();
    assert_fork_excludes(
        &history(&copy, "main").await,
        &queued_id,
        Some(&queued),
        "prefix before the queued file",
    );

    let injected = source
        .input(
            InputMessageData {
                blocks: vec![InputBlock::Raw {
                    text: "injected context".into(),
                    key: None,
                    retire: false,
                }],
                ..Default::default()
            },
            "main",
        )
        .await
        .unwrap();
    settle(&mut client, &sid, "main").await;
    let refused = client
        .rpc(
            "session.fork.resolve",
            json!({"sessionId":sid,"branchId":"main","anchor":{"kind":"user","id":injected.id}}),
        )
        .await;
    assert_eq!(error(&refused).0, "session_invalid_input", "{refused}");
    let cut = injected.sequence - 1;
    let reply = fork(&mut client, &sid, cut).await;
    let fid = forked(&reply);
    let copied = history(&agent.get_session(&fid).unwrap(), "main").await;
    let prefix = chain_events(&source, "main", ..=cut).await.unwrap();
    assert_eq!(
        copied[..cut as usize]
            .iter()
            .map(|event| event.id.clone())
            .collect::<Vec<_>>(),
        prefix
            .iter()
            .map(|event| event.id.clone())
            .collect::<Vec<_>>(),
        "a raw input without an operator message is cut exactly at its previous position"
    );
    assert!(copied.iter().all(|event| event.id != injected.id));
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_input_replacement_in_the_default_child_survives_a_flattened_fork() {
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;
    use dim_agent_types::{InputBlock, InputMessageData, InputMode, ROOT_BRANCH_ID};

    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    turn(&mut client, &sid, "prefix").await;
    let old = turn_on(&mut client, &sid, ROOT_BRANCH_ID, "old").await;
    let (child, _) = replace_message(&mut client, &sid, ROOT_BRANCH_ID, old, "new").await;
    let source = agent.get_session(&sid).unwrap();
    source.idle(&child).await.unwrap();
    let file = put_attachment(&mut client, &sid, "tail.txt", "notes").await;
    let mut running = hold_first_preparation(&sid, &child);
    source
        .submit("running".into(), InputMode::Queue, &child)
        .await
        .unwrap();
    settled("the child is running", running.arrived()).await;
    let first = source
        .submit("first".into(), InputMode::Queue, &child)
        .await
        .unwrap();
    let hidden = source
        .input(
            InputMessageData {
                blocks: vec![InputBlock::Raw {
                    text: "automation".into(),
                    key: None,
                    retire: false,
                }],
                mode: Some(InputMode::Queue),
                ..Default::default()
            },
            &child,
        )
        .await
        .unwrap();
    let (tail, _) = submit_blocks(
        &mut client,
        &sid,
        &child,
        vec![json!({"type":"text","text":"tail"}), file],
    )
    .await;
    let edit = client
        .rpc(
            "session.input.update",
            json!({
                "sessionId":sid,"branchId":child,"inputId":first.id,
                "user":{"content":[{"type":"text","text":"edited"}]}
            }),
        )
        .await;
    assert_eq!(edit["result"]["status"], "updated", "{edit}");
    let pending = client
        .rpc(
            "session.input.pending",
            json!({"sessionId":sid,"branchId":child}),
        )
        .await;
    let inputs = pending["result"]["inputs"].as_array().unwrap();
    assert_eq!(inputs.len(), 3);
    assert_eq!(inputs[0]["inputId"], hidden.id);
    assert_eq!(inputs[1]["inputId"], edit["result"]["inputId"]);
    let new_tail = inputs[2]["inputId"].as_str().unwrap();
    assert_ne!(new_tail, tail);
    running.release();
    let at = source.idle(&child).await.unwrap();
    let copy = forked(
        &client
            .rpc(
                "session.fork",
                json!({"sessionId":sid,"branchId":child,"at":at}),
            )
            .await,
    );
    let copied = agent.get_session(&copy).unwrap();
    let events = history(&copied, ROOT_BRANCH_ID).await;
    assert!(attachment_companion(&events, new_tail).is_some());
    for (id, successor) in [
        (&first.id, &inputs[1]["inputId"]),
        (&tail, &inputs[2]["inputId"]),
    ] {
        let read = client
            .rpc(
                "session.turn.get",
                json!({
                    "sessionId":copy,"branchId":ROOT_BRANCH_ID,"inputId":id
                }),
            )
            .await;
        assert_eq!(read["result"]["inputDeleted"], true, "{read}");
        assert_eq!(read["result"]["replacedBy"], *successor, "{read}");
    }
    assert!(events.iter().any(
        |event| matches!(&event.kind, EventKind::InputConsumed(data) if data.input_id == hidden.id)
    ));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_fork_steps_back_over_its_own_attachment_record() {
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    turn(&mut client, &sid, "prefix before the edit").await;
    let old = turn_on(&mut client, &sid, "main", "edit this message").await;
    let (child, _) = replace_message(&mut client, &sid, "main", old, "edited message").await;
    agent.get_session(&sid).unwrap().idle(&child).await.unwrap();
    let upload = put_attachment(&mut client, &sid, "child.txt", "child file").await;
    let (message, sequence) = submit_blocks(
        &mut client,
        &sid,
        &child,
        vec![
            json!({"type":"text","text":"child message with a file"}),
            upload.clone(),
        ],
    )
    .await;
    settle(&mut client, &sid, &child).await;
    let source = agent.get_session(&sid).unwrap();
    assert!(
        attachment_companion(&history(&source, &child).await, &message).is_some(),
        "the child message has an attachment companion"
    );
    let reply = client
        .rpc(
            "session.fork",
            json!({"sessionId":sid,"branchId":child,"at":sequence - 1}),
        )
        .await;
    let fid = forked(&reply);
    let copy = agent.get_session(&fid).unwrap();
    copy.idle("main").await.unwrap();
    assert_fork_excludes(
        &history(&copy, "main").await,
        &message,
        Some(&upload),
        "prefix before the edit",
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

struct ExpiryCutGate(
    rutis::host::Key<dim_agent_runtime::Timeline>,
    rutis::host::Key<dim_agent_runtime::Dispatcher>,
);

impl rutis::host::DynPlugin for ExpiryCutGate {
    fn name(&self) -> &str {
        "ExpiryCutGate"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.0.erase(), self.1.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.0)?.clone();
            ctx.require_at(&self.1)?.listen(
                ctx,
                "ExpiryCutGate".into(),
                vec!["review/expiry-gate".into()],
                Arc::new(move |marker| {
                    let timeline = timeline.clone();
                    Box::pin(async move {
                        let prepared = marker.sequence + 3;
                        tokio::time::timeout(Duration::from_secs(15), timeline.published(prepared))
                            .await
                            .expect("the preparation follows the expiry and its checkpoint")
                            .unwrap();
                        Ok(())
                    })
                }),
            )?;
            Ok(rutis::host::Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_copy_replays_a_compaction_that_starts_at_an_expiry_checkpoint() {
    use dim_agent_capabilities::prompt::{Prompt, testing::hold_first_preparation};
    use dim_agent_types::{
        ContextCompactionResult, ContextScopeData, ContextScopeStatus, ExtensionEvent,
        PromptDelivery, PromptScope,
    };

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    let line = source.line("main").unwrap();
    let scope = PromptScope::Task {
        timeline: "main".into(),
        id: "expiry-at-the-boundary".into(),
    };
    let transition = |status| {
        EventKind::ContextScope(ContextScopeData {
            scope: scope.clone(),
            status,
        })
    };
    let timeline = line.timeline();
    let opened = timeline
        .append(transition(ContextScopeStatus::Started).into())
        .unwrap();
    line.reached(opened.sequence).await.unwrap();
    let mut rule = review2_prompt("expiry-rule", "while active", PromptDelivery::Context);
    rule.sources[0].target.scope = scope.clone();
    rule.sources[0].entry.as_mut().unwrap().scope = scope.clone();
    line.service::<Prompt>()
        .unwrap()
        .configure(rule)
        .await
        .unwrap();
    let mut held = hold_first_preparation(&sid, "main");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid, "branchId":"main", "text":"x".repeat(56_000)}),
            )
            .await,
    );
    settled("the first model request is being prepared", held.arrived()).await;
    let marker = ExtensionEvent::new("review", "expiry-gate", json!({})).unwrap();
    let batch = timeline
        .append_batch(vec![
            transition(ContextScopeStatus::Ended).into(),
            EventKind::Extension(marker).into(),
        ])
        .unwrap();
    let recovery_at = batch.last().unwrap().sequence + 2;
    settled(
        "the expiry batch is published",
        timeline.published(recovery_at),
    )
    .await
    .unwrap();
    held.release();
    source.idle("main").await.unwrap();
    let events = history(&source, "main").await;
    let checkpoint = events.iter().find(|e| e.sequence == recovery_at).unwrap();
    assert_eq!(checkpoint.kind.key(), "prompt-state/recovered");
    let compacted = events
        .iter()
        .find(|event| {
            matches!(&event.kind, EventKind::ContextCompaction(data)
                if data.through == recovery_at && matches!(&data.outcome,
                    ContextCompactionResult::Completed { retain_from, .. }
                    if retain_from == &checkpoint.id))
        })
        .expect("automatic compaction must actually choose the expiry checkpoint");
    turn_on(&mut client, &sid, "main", "consume expiry").await;
    let old = turn_on(&mut client, &sid, "main", "old question").await;
    let (child, _) = replace_message(&mut client, &sid, "main", old, "new question").await;
    source.idle(&child).await.unwrap();
    let fid = review2_fork_line(&mut client, &sid, &child, source.sequence(&child).unwrap()).await;
    let copy = agent.get_session(&fid).unwrap();
    let copied = history(&copy, "main").await;
    let fact = copied.iter().find(|e| e.id == compacted.id).unwrap();
    let EventKind::ContextCompaction(data) = &fact.kind else {
        panic!("the compaction must survive the copy");
    };
    let ContextCompactionResult::Completed { retain_from, .. } = &data.outcome else {
        panic!("the compaction must still be complete");
    };
    let root = copy.line("main").unwrap();
    let rendered = HistoryRenderer::default()
        .rendered_stream(root.timeline(), root.sequence(), 256)
        .await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        copied.iter().any(|e| &e.id == retain_from) && rendered.is_ok(),
        "copied compaction refers to missing event {retain_from}, replay error {:?}",
        rendered.err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_copy_at_the_first_expiry_checkpoint_keeps_both_notices() {
    use dim_agent_capabilities::{history::project_batch, prompt::Prompt};
    use dim_agent_types::{ContextScopeData, ContextScopeStatus, PromptDelivery, PromptScope};

    let store = Store::new();
    let (server, agent) = launch_summarizing(&store).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = session(&mut client).await;
    let source = agent.get_session(&sid).unwrap();
    let old = turn_on(&mut client, &sid, "main", "old").await;
    let (child, _) = replace_message(&mut client, &sid, "main", old, "edited").await;
    source.idle(&child).await.unwrap();
    let line = source.line(&child).unwrap();
    let prompt = line.service::<Prompt>().unwrap();
    let mut ends = Vec::new();
    for name in ["expiry-rule-a", "expiry-rule-b"] {
        let scope = PromptScope::Task {
            timeline: child.clone(),
            id: name.into(),
        };
        let transition = |status| {
            EventKind::ContextScope(ContextScopeData {
                scope: scope.clone(),
                status,
            })
        };
        let started = line
            .timeline()
            .append(transition(ContextScopeStatus::Started).into())
            .unwrap();
        line.reached(started.sequence).await.unwrap();
        let mut change = review2_prompt(name, name, PromptDelivery::Context);
        change.sources[0].target.scope = scope.clone();
        change.sources[0].entry.as_mut().unwrap().scope = scope.clone();
        prompt.configure(change).await.unwrap();
        ends.push(transition(ContextScopeStatus::Ended).into());
    }
    turn_on(&mut client, &sid, &child, "use both rules").await;
    let ended = line.timeline().append_batch(ends).unwrap();
    line.reached(ended.last().unwrap().sequence).await.unwrap();
    line.reached(line.timeline().committed()).await.unwrap();
    let events = history(&source, &child).await;
    let notices = expiry_notices(&events);
    assert_eq!(notices.len(), 2);
    let at = line.timeline().batch_end_at(notices[0]).await.unwrap();
    assert!(at < notices[1]);
    let first = events
        .iter()
        .find(|e| e.sequence == at && e.kind.key() == "prompt-state/recovered")
        .unwrap();
    let EventKind::Extension(checkpoint) = &first.kind else {
        unreachable!()
    };
    assert!(
        checkpoint.data()["state"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["source"] == "expiry-rule-b")
    );
    let fid = review2_fork_line(&mut client, &sid, &child, at).await;
    let copy = agent.get_session(&fid).unwrap();
    turn_on(&mut client, &fid, "main", "continue").await;
    let copied = history(&copy, "main").await;
    let remaining = project_batch(&copied, None, "main")
        .unwrap()
        .state
        .delivered
        .into_iter()
        .filter(|entry| entry.key.contains("expiry-rule-"))
        .map(|entry| entry.key)
        .collect::<Vec<_>>();
    let (a, b) = (
        rule_notices(&copied, "expiry-rule-a").len(),
        rule_notices(&copied, "expiry-rule-b").len(),
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(b, 1, "the second rule lost its notice: a={a} b={b}");
    assert!(
        (1..=2).contains(&a),
        "the first rule's notice is missing or repeats more than once: a={a}"
    );
    assert!(
        remaining.is_empty(),
        "a retired rule is still delivered: {remaining:?}"
    );
}
